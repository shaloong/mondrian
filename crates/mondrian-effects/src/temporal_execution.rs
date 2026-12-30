//! Exact finite temporal sampling and ROI execution over the one compiled Effect IR.
//!
//! This Module is the budget-aware scalar semantic reference for CPU execution
//! and future SIMD/GPU adapters. It consumes [`crate::CompiledEffectGraph`]
//! directly; it does not introduce a second graph or reinterpret definition
//! contracts.

mod gpu;
mod program;
mod schedule;
#[cfg(test)]
mod source_tests;

pub use gpu::{
    EffectTemporalGpuPlanBlocker, PreparedEffectTemporalGpuExecution, TemporalGpuContext,
    TemporalGpuLeaf, TemporalGpuLeafRequest, TemporalGpuStep, TemporalGpuStepOperation,
    TemporalGpuValue,
};

use crate::adjustment::{
    apply_render_op_f32_region_controlled, render_op_f32_scratch_frames, EffectRasterRegion,
};
use crate::execution::{
    apply_alpha_mask_f32_region_controlled, blend_rgba_f32_region_controlled,
    combine_alpha_masks_f32_controlled, invert_alpha_mask_f32_in_place, matte_mix_f32_controlled,
};
use crate::execution_session::EffectTemporalCachedOutput;
use crate::mask_raster::PreparedMaskRasterSet;
use crate::{
    CompiledEffectGraph, EffectExecutionDemand, EffectExecutionDemandError, EffectExecutionSession,
    EffectFrameExtent, EffectGraphNodeId, EffectGraphNodeKind, EffectInputRoi, EffectPixelRoi,
    EffectProcessingBackend, EffectResourceLifetime, EffectRoiHalo, EffectStateModel,
    EffectTemporalBoundary, EffectTemporalSpan, EffectWorkingPrecision, PreparedEffectInput,
    PreparedEffectProgram,
};
use mondrian_core::{ExecutionCancellationToken, TimelineTime};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use program::{prepare_temporal_value_program, PreparedTemporalValueProgram, TemporalValueAddress};
use schedule::{plan_temporal_tiles, temporal_scalar_required_bytes};

type TemporalSampleEvaluation = Result<(Arc<CompiledEffectGraph>, i64), String>;
type TemporalSampleEvaluator<'a> = &'a mut dyn FnMut(TimelineTime) -> TemporalSampleEvaluation;

/// Complete immutable identity of the source adapter and every time/pixel
/// mapping it exposes to one Effect program.
///
/// The fingerprint must cover the source revision, physical stream,
/// Clip-to-source or nested-Sequence mapping, color/alpha interpretation,
/// geometry, and frame-seed grid. A path, durable entity ID, or truncated hash
/// is not sufficient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectTemporalSourceIdentity([u8; 32]);

impl EffectTemporalSourceIdentity {
    /// Bind one complete canonical semantic fingerprint.
    pub const fn from_complete_semantic_fingerprint(fingerprint: [u8; 32]) -> Self {
        Self(fingerprint)
    }

    /// Complete provider identity.
    pub const fn semantic_fingerprint(self) -> [u8; 32] {
        self.0
    }
}

/// Whether the request continues ordinary evaluation or follows a scheduler
/// discontinuity.
///
/// This fact is evidence, not a processor-owned rule key. Finite temporal
/// stateless execution is random-access in either case. Stateful contracts
/// remain fail-closed until an ordered Effect continuity Session exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectExecutionContinuity {
    /// Ordinary evaluation in the same scheduler run.
    Continuous,
    /// Seek, source switch, graph change, or other discontinuous re-entry.
    Discontinuous,
}

/// One exact temporal/ROI output request.
#[derive(Debug, Clone)]
pub struct EffectTemporalExecutionRequest {
    generation: u64,
    continuity: EffectExecutionContinuity,
    output_time: TimelineTime,
    output_frame_seed: i64,
    frame_extent: EffectFrameExtent,
    sampling: mondrian_core::ImageSampling,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
}

impl EffectTemporalExecutionRequest {
    /// Construct a request bound to one immutable scheduler generation.
    pub fn new(
        generation: u64,
        continuity: EffectExecutionContinuity,
        output_time: TimelineTime,
        frame_extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        output_roi: EffectPixelRoi,
        cancellation: ExecutionCancellationToken,
    ) -> Self {
        Self {
            generation,
            continuity,
            output_time,
            output_frame_seed: frame_seed_for_output(output_time),
            frame_extent,
            sampling,
            output_roi,
            cancellation,
        }
    }

    /// Bind the exact deterministic seed used by the current-time Effect DAG.
    ///
    /// Timeline execution supplies the same seed carried by its ordinary
    /// single-frame render plan. Source tiles cannot infer this value from a
    /// retimed Clip coordinate.
    pub const fn with_output_frame_seed(mut self, output_frame_seed: i64) -> Self {
        self.output_frame_seed = output_frame_seed;
        self
    }

    /// Scheduler generation that owns every provider request and cache entry.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Continuity evidence supplied by the scheduler.
    pub const fn continuity(&self) -> EffectExecutionContinuity {
        self.continuity
    }

    /// Exact Clip visual-author-domain output time.
    pub const fn output_time(&self) -> TimelineTime {
        self.output_time
    }

    /// Deterministic seed for Effects evaluated at `output_time`.
    pub const fn output_frame_seed(&self) -> i64 {
        self.output_frame_seed
    }

    /// Complete frame coordinate extent.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Original sample shape and X/Y density; cropping preserves this metadata.
    pub const fn sampling(&self) -> mondrian_core::ImageSampling {
        self.sampling
    }

    /// Requested half-open output region.
    pub const fn output_roi(&self) -> EffectPixelRoi {
        self.output_roi
    }

    /// Monotonic cancellation authority for this generation.
    pub const fn cancellation(&self) -> &ExecutionCancellationToken {
        &self.cancellation
    }
}

/// One source request emitted by the scalar temporal executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectTemporalFrameRequest {
    generation: u64,
    time: TimelineTime,
    frame_extent: EffectFrameExtent,
    sampling: mondrian_core::ImageSampling,
    input_roi: EffectInputRoi,
    exact_halo: Option<EffectRoiHalo>,
    precision: EffectWorkingPrecision,
}

/// Immutable, exact source-demand set collected from one compiled Effect graph.
///
/// This is the boundary between low-frequency graph evaluation and concrete
/// media work. Preview may schedule every request asynchronously; Export may
/// resolve the same requests synchronously inside its job. Neither consumer is
/// allowed to ask the scalar executor to decode while it is walking the graph.
#[derive(Debug, Clone)]
pub struct EffectTemporalFrameDemandBatch {
    generation: u64,
    requests: Arc<[EffectTemporalFrameRequest]>,
    coverage_bytes: usize,
}

impl EffectTemporalFrameDemandBatch {
    /// Scheduler generation that owns every request in this frozen batch.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact, de-duplicated requests in deterministic evaluation order.
    pub fn requests(&self) -> &[EffectTemporalFrameRequest] {
        &self.requests
    }

    /// Whether this batch has no pixel dependency.
    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }

    /// Exact Float32 source-coverage bytes that must be frozen before
    /// execution. Callers use this for resource admission before materializing
    /// any tile.
    pub const fn coverage_bytes(&self) -> usize {
        self.coverage_bytes
    }
}

/// Immutable time-expanded temporal execution prepared from one exact Effect
/// stack and all exact-time graph evaluations it reaches.
///
/// This value is the only authority shared by demand collection and pixel
/// execution. Consumers cannot accidentally freeze dependencies from one
/// graph projection and execute another.
#[derive(Debug, Clone)]
pub struct PreparedEffectTemporalExecution {
    graph: Arc<CompiledEffectGraph>,
    request: EffectTemporalExecutionRequest,
    program: Arc<PreparedTemporalValueProgram>,
    demands: EffectTemporalFrameDemandBatch,
    auxiliary_demands: EffectTemporalAuxiliaryDemandBatch,
}

/// Frozen time-expanded values and exact source instants, before an image
/// producer has selected a raster. This is the same program later executed by
/// `PreparedEffectTemporalExecution`; it owns no pixels or attempt authority.
#[derive(Debug, Clone)]
pub struct PreparedEffectTemporalProgram {
    graph: Arc<CompiledEffectGraph>,
    program: Arc<PreparedTemporalValueProgram>,
    auxiliary_demands: EffectTemporalAuxiliaryDemandBatch,
}

impl PreparedEffectTemporalExecution {
    /// Freeze an already immutable static graph through the original temporal
    /// planner. Author-time reevaluation must use PreparedEffectProgram instead.
    /// This also lets a source owner prepare the canonical raw-Source graph
    /// without introducing a separate demand or materialization protocol.
    pub fn from_compiled(
        graph: Arc<CompiledEffectGraph>,
        request: &EffectTemporalExecutionRequest,
    ) -> Result<Self, EffectTemporalExecutionError> {
        let prepared = prepare_temporal_execution_inner(graph, request, None)?;
        if prepared.program.temporal_nodes() != 0 {
            ensure_temporal_program(&prepared.program)?;
        }
        Ok(prepared)
    }
}

impl PreparedEffectTemporalProgram {
    /// Root compiled graph frozen at the exact requested time. A caller may
    /// retain it for ordinary execution only after proving current-frame-only
    /// semantics; sampled graphs remain owned by this time-expanded program.
    pub const fn graph(&self) -> &Arc<CompiledEffectGraph> {
        &self.graph
    }

    /// Source-image scale capability of this exact frozen root graph. Image
    /// producers negotiate geometry before spatial demand expansion.
    pub fn image_scale_requirement(&self) -> crate::EffectImageScaleRequirement {
        self.graph.image_scale_requirement()
    }

    /// Exact, ordered source instants for early scheduling without a pixel ROI.
    pub fn source_times(&self) -> &[TimelineTime] {
        self.program.source_times()
    }

    /// Exact auxiliary rasters this program reads, by context and slot.
    pub const fn auxiliary_demands(&self) -> &EffectTemporalAuxiliaryDemandBatch {
        &self.auxiliary_demands
    }

    /// Frozen evaluation graph at the author's exact instant.
    pub fn graph_at(&self, time: TimelineTime) -> Option<&Arc<CompiledEffectGraph>> {
        self.program
            .contexts()
            .iter()
            .find(|context| context.time == time)
            .map(|context| &context.graph)
    }

    /// Bind the producer-selected image domain without evaluating author state
    /// again. Output time and seed must still address this frozen program.
    pub fn bind_image_domain(
        &self,
        request: &EffectTemporalExecutionRequest,
    ) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
        let root = self.program.context(0)?;
        if root.time != request.output_time
            || root.frame_seed != request.output_frame_seed
            || self.auxiliary_demands.generation() != request.generation
        {
            return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                reason:
                    "image-domain binding changed the frozen temporal time, seed, or generation",
            });
        }
        bind_temporal_image_domain(self, request)
    }
}

impl PreparedEffectTemporalExecution {
    /// Root compiled Effect IR at the requested output instant.
    pub const fn graph(&self) -> &Arc<CompiledEffectGraph> {
        &self.graph
    }

    /// Frozen evaluation graph at one exact sampled author time.
    pub fn graph_at(&self, time: TimelineTime) -> Option<&Arc<CompiledEffectGraph>> {
        self.program
            .contexts()
            .iter()
            .find(|context| context.time == time)
            .map(|context| &context.graph)
    }

    /// Exact scheduler-owned execution request.
    pub const fn request(&self) -> &EffectTemporalExecutionRequest {
        &self.request
    }

    /// Exact raw-source dependencies of the complete expanded execution.
    pub const fn demands(&self) -> &EffectTemporalFrameDemandBatch {
        &self.demands
    }

    /// Exact auxiliary rasters this execution reads, by context and slot.
    pub const fn auxiliary_demands(&self) -> &EffectTemporalAuxiliaryDemandBatch {
        &self.auxiliary_demands
    }

    /// An invocation-owned identity prefix can return its frozen Source as
    /// the result. Shared providers, crops and graphs with executable values
    /// continue through the scalar evaluator.
    pub(crate) fn try_forward_source(
        &self,
        frames: &PreparedTemporalFrameSet,
        resources: &mut crate::EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Option<EffectFrameTileF32>, EffectTemporalExecutionError> {
        let source = TemporalValueAddress::Source(self.request.output_time);
        let [demand] = self.demands.requests() else {
            return Ok(None);
        };
        if self.program.root() != source
            || self.program.ordered_values() != [source]
            || frames.source_identity.is_some()
            || frames.requests() != self.demands.requests()
            || demand.time() != self.request.output_time
            || demand.input_roi().region() != self.request.output_roi
            || self.request.output_roi.is_empty()
        {
            return Ok(None);
        }
        let Some(tile) = frames.frames.get(demand).filter(|tile| {
            tile.owns_unique_backing() && tile.retained_bytes() == frames.retained_coverage_bytes()
        }) else {
            return Ok(None);
        };
        let request = scoped_input_request(&self.request, control);
        processor_input_checkpoint(&request, control)?;
        let prepared = prepare_temporal_scalar_request(
            &self.graph,
            &request,
            Arc::clone(&self.program),
            frames,
            &NoAuxiliaryProvider,
            false,
        );
        processor_input_checkpoint(&request, control)?;
        let prepared = prepared?;
        if prepared.demand.input_roi().region() != tile.roi()
            || prepared.demand.output_roi() != tile.roi()
        {
            return Ok(None);
        }
        let required = held_bytes
            .checked_add(tile.retained_bytes())
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        let admission = resources.acquire_transient(required);
        processor_input_checkpoint(&request, control)?;
        admission?;
        // The caller consumes the frame set on return. Share its immutable
        // allocation briefly so the set stays complete for its entire lifetime.
        let mut tile = tile.clone();
        tile.frame_seed = request.output_frame_seed;
        Ok(Some(tile))
    }
}

impl EffectTemporalFrameRequest {
    /// Owning scheduler generation.
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Exact Clip-domain source instant requested by the graph.
    pub const fn time(self) -> TimelineTime {
        self.time
    }

    /// Complete coordinate extent shared by every tile.
    pub const fn frame_extent(self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Original sample shape and X/Y density; cropping preserves this metadata.
    pub const fn sampling(&self) -> mondrian_core::ImageSampling {
        self.sampling
    }

    /// Concrete required source region and strength of its ROI evidence.
    pub const fn input_roi(self) -> EffectInputRoi {
        self.input_roi
    }

    /// Exact finite halo, or `None` for an unknown conservative full-frame
    /// request.
    pub const fn exact_halo(self) -> Option<EffectRoiHalo> {
        self.exact_halo
    }

    /// Exact requested working representation.
    pub const fn precision(self) -> EffectWorkingPrecision {
        self.precision
    }
}

/// Immutable contiguous Float32 coverage or output tile.
#[derive(Debug, Clone)]
pub struct EffectFrameTileF32 {
    time: TimelineTime,
    frame_extent: EffectFrameExtent,
    sampling: mondrian_core::ImageSampling,
    roi: EffectPixelRoi,
    frame_seed: i64,
    format: crate::EffectValueFormat,
    pixels: Arc<Vec<[f32; 4]>>,
}

pub(crate) const fn temporal_coverage_format() -> crate::EffectValueFormat {
    crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    )
}

impl EffectFrameTileF32 {
    /// Transfer uniquely owned pixels without a copy. Shared tiles return
    /// unchanged so callers can explicitly admit any required materialization.
    /// This never allocates or silently clones cached/source pixels.
    pub fn try_into_pixels(self) -> Result<Vec<[f32; 4]>, Self> {
        let Self {
            time,
            frame_extent,
            sampling,
            roi,
            frame_seed,
            format,
            pixels,
        } = self;
        match Arc::try_unwrap(pixels) {
            Ok(pixels) => Ok(pixels),
            Err(pixels) => Err(Self {
                time,
                frame_extent,
                sampling,
                roi,
                frame_seed,
                format,
                pixels,
            }),
        }
    }

    /// Transfer a uniquely owned validated tile as its packed Float32 raster.
    /// Its packed extent, representation and pixel validation still apply
    /// to the same allocation. Shared ownership returns the tile unchanged.
    pub fn try_into_float_frame(self) -> Result<crate::EffectFloatFrame, Self> {
        let extent = EffectFrameExtent::new(self.roi.width(), self.roi.height());
        let format = self.format;
        let sampling = self.sampling;
        self.try_into_pixels().map(|pixels| {
            crate::EffectFloatFrame::from_validated_parts(extent, format, sampling, pixels)
        })
    }

    /// Stage the exact requested coverage of a working frame and validate the retained tile.
    pub fn from_working_frame(
        frame: &mondrian_core::color::WorkingRgbaF32Frame,
        request: EffectTemporalFrameRequest,
        frame_seed: i64,
        checkpoint: &mut impl FnMut() -> Result<(), EffectTemporalFrameProviderError>,
    ) -> Result<Self, EffectTemporalFrameProviderError> {
        checkpoint()?;
        if frame.sampling != request.sampling() {
            return Err(crate::EffectFloatFrameError::SamplingMismatch {
                expected: request.sampling(),
                actual: frame.sampling,
            }
            .into());
        }
        let extent = request.frame_extent();
        let roi = request.input_roi().region();
        let invalid = |reason: &str| EffectTemporalFrameProviderError::InvalidTile {
            reason: reason.to_owned(),
        };
        if extent != EffectFrameExtent::new(frame.width, frame.height)
            || roi != clamp_roi(roi, extent)
        {
            return Err(invalid(
                "source extent or ROI differs from the temporal request",
            ));
        }
        let source_width = frame.width as usize;
        if source_width.checked_mul(frame.height as usize) != Some(frame.data.len()) {
            return Err(invalid(
                "source extent differs from the working frame storage",
            ));
        }
        let count =
            checked_pixel_count(roi).ok_or_else(|| invalid("source ROI storage overflowed"))?;
        let mut pixels = Vec::with_capacity(count);
        let coverage = temporal_coverage_format().alpha();
        // Independent RGB needs no arithmetic. Check the stricter of the
        // source and destination alpha domains before copying a whole block.
        // On failure the scalar path preserves the first conversion error.
        use mondrian_core::ColorFrameAlpha;
        let copy_contract = match frame.alpha {
            ColorFrameAlpha::Opaque => Some(ColorFrameAlpha::Opaque),
            ColorFrameAlpha::StraightFloat => Some(coverage),
            _ => None,
        };
        if !roi.is_empty() {
            for y in roi.y()..roi.y() + roi.height() {
                let start = y as usize * source_width + roi.x() as usize;
                let row = &frame.data[start..start + roi.width() as usize];
                for block in row.chunks(4096) {
                    checkpoint()?;
                    if frame.alpha == coverage
                        || copy_contract.is_some_and(|alpha| alpha.admits_rgba_f32(block))
                    {
                        // The tile constructor validates the unchanged samples below.
                        pixels.extend_from_slice(block);
                    } else {
                        for &sample in block {
                            pixels.push(crate::convert_alpha_sample(
                                sample,
                                frame.alpha,
                                coverage,
                            )?);
                        }
                    }
                }
            }
        }
        Self::new_controlled(
            request.time(),
            extent,
            frame.sampling,
            roi,
            frame_seed,
            pixels,
            checkpoint,
        )
    }

    /// Validate and retain one normalized straight scene-linear source tile.
    pub fn new(
        time: TimelineTime,
        frame_extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        roi: EffectPixelRoi,
        frame_seed: i64,
        pixels: Vec<[f32; 4]>,
    ) -> Result<Self, EffectTemporalFrameProviderError> {
        Self::from_shared(
            time,
            frame_extent,
            sampling,
            roi,
            frame_seed,
            Arc::new(pixels),
        )
    }

    /// Validate a normalized straight source tile under the original render deadline.
    pub fn new_controlled(
        time: TimelineTime,
        frame_extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        roi: EffectPixelRoi,
        frame_seed: i64,
        pixels: Vec<[f32; 4]>,
        checkpoint: &mut impl FnMut() -> Result<(), EffectTemporalFrameProviderError>,
    ) -> Result<Self, EffectTemporalFrameProviderError> {
        Self::from_shared_with_format(
            time,
            frame_extent,
            sampling,
            roi,
            frame_seed,
            temporal_coverage_format(),
            Arc::new(pixels),
            checkpoint,
        )
    }

    fn from_shared(
        time: TimelineTime,
        frame_extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        roi: EffectPixelRoi,
        frame_seed: i64,
        pixels: Arc<Vec<[f32; 4]>>,
    ) -> Result<Self, EffectTemporalFrameProviderError> {
        Self::from_shared_with_format(
            time,
            frame_extent,
            sampling,
            roi,
            frame_seed,
            temporal_coverage_format(),
            pixels,
            &mut || Ok(()),
        )
    }

    /// Retain an exact typed image without changing association, domain or
    /// precision. Temporal coverage consumers still require their declared
    /// normalized straight scene-linear representation.
    pub fn new_with_format(
        time: TimelineTime,
        frame_extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        roi: EffectPixelRoi,
        frame_seed: i64,
        format: crate::EffectValueFormat,
        pixels: Vec<[f32; 4]>,
    ) -> Result<Self, EffectTemporalFrameProviderError> {
        Self::from_shared_with_format(
            time,
            frame_extent,
            sampling,
            roi,
            frame_seed,
            format,
            Arc::new(pixels),
            &mut || Ok(()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_shared_with_format(
        time: TimelineTime,
        frame_extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        roi: EffectPixelRoi,
        frame_seed: i64,
        format: crate::EffectValueFormat,
        pixels: Arc<Vec<[f32; 4]>>,
        checkpoint: &mut impl FnMut() -> Result<(), EffectTemporalFrameProviderError>,
    ) -> Result<Self, EffectTemporalFrameProviderError> {
        let expected =
            checked_pixel_count(roi).ok_or(EffectTemporalFrameProviderError::InvalidTile {
                reason: "tile pixel count overflowed addressable memory".to_owned(),
            })?;
        if pixels.len() != expected {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: format!(
                    "tile contains {} pixels but ROI requires {expected}",
                    pixels.len()
                ),
            });
        }
        if roi != clamp_roi(roi, frame_extent) {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: "tile ROI exceeds the complete frame extent".to_owned(),
            });
        }
        crate::EffectFloatFrameView::new(
            EffectFrameExtent::new(roi.width(), roi.height()),
            format,
            sampling,
            pixels.as_slice(),
        )
        .validate_controlled(checkpoint)?;
        Ok(Self {
            time,
            frame_extent,
            sampling,
            roi,
            frame_seed,
            format,
            pixels,
        })
    }

    /// Exact source time.
    pub const fn time(&self) -> TimelineTime {
        self.time
    }

    /// Complete source coordinate extent.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Original sample shape and X/Y density; cropping preserves this metadata.
    pub const fn sampling(&self) -> mondrian_core::ImageSampling {
        self.sampling
    }

    /// Half-open source region represented by `pixels`.
    pub const fn roi(&self) -> EffectPixelRoi {
        self.roi
    }

    /// Deterministic frame seed for this exact evaluation instant.
    pub const fn frame_seed(&self) -> i64 {
        self.frame_seed
    }

    /// Actual retained pixel representation; never inferred from pixel values.
    pub const fn format(&self) -> crate::EffectValueFormat {
        self.format
    }

    /// Owned pixel backing capacity, excluding shared immutable compiler data.
    pub fn retained_bytes(&self) -> usize {
        self.pixels.capacity().saturating_mul(std::mem::size_of::<[f32; 4]>())
    }

    pub(crate) const fn backing_owner_bytes() -> usize {
        std::mem::size_of::<Vec<[f32; 4]>>() + 2 * std::mem::size_of::<usize>()
    }

    pub(crate) fn owns_unique_backing(&self) -> bool {
        Arc::strong_count(&self.pixels) == 1
    }

    /// Pixels in the declared format, in row-major order.
    pub fn pixels(&self) -> &[[f32; 4]] {
        self.pixels.as_slice()
    }

    /// Transfer the existing immutable backing without copying pixels. A
    /// consumer needing a Vec can unwrap unique ownership, or explicitly admit
    /// and copy aliased backing while retaining its original format metadata.
    pub fn into_shared_pixels(self) -> Arc<Vec<[f32; 4]>> {
        self.pixels
    }
}

/// Failure returned by a concrete temporal source Adapter.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectTemporalFrameProviderError {
    /// The owning execution generation was canceled.
    #[error("effect temporal frame request was canceled")]
    Canceled,
    /// Source decode, nested evaluation, or another recoverable dependency
    /// could not provide the exact request.
    #[error("effect temporal frame provider failed: {reason}")]
    Unavailable {
        /// Adapter-owned failure reason.
        reason: String,
    },
    /// The Adapter exposed malformed coverage or copied an invalid region.
    #[error("effect temporal frame provider produced invalid coverage: {reason}")]
    InvalidTile {
        /// Exact contract violation.
        reason: String,
    },
}

impl From<crate::EffectFloatFrameError> for EffectTemporalFrameProviderError {
    fn from(error: crate::EffectFloatFrameError) -> Self {
        Self::InvalidTile { reason: error.to_string() }
    }
}

/// Adapter that copies prepared Clip-domain source or nested-Sequence pixels
/// into an executor-owned destination.
///
/// The executor reserves the exact destination capacity before crossing this
/// seam. Implementations must not perform decode, color conversion, nested
/// evaluation, or hidden allocation here; production uses an immutable
/// [`PreparedTemporalFrameSet`] assembled before pixel execution.
pub trait EffectTemporalFrameProvider {
    /// Complete immutable source/mapping identity used by cache admission.
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError>;

    /// Exact immutable source-coverage bytes retained for this execution.
    fn retained_coverage_bytes(&self) -> usize;

    /// Copy exactly the requested region and Float32 representation.
    ///
    /// `destination` is empty and already has capacity for the exact request.
    /// Success requires appending exactly that many row-major pixels.
    /// Implementations must observe `cancellation` at bounded checkpoints. A
    /// canceled result may not populate a decode or Effect cache.
    fn copy_frame(
        &mut self,
        request: EffectTemporalFrameRequest,
        cancellation: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError>;
}

/// A fully resolved immutable temporal batch.
///
/// Construction proves that each graph demand has exactly one matching
/// coverage tile and that no unrequested tile entered the set. `copy_frame`
/// may copy any exact subregion covered by one frozen tile, enabling
/// budget-driven execution tiling without asking Preview or Export to decode
/// the same source again. It performs no decode, nested evaluation, title
/// rasterization, color conversion, or allocation.
#[derive(Debug, Clone)]
pub struct PreparedTemporalFrameSet {
    source_identity: Option<EffectTemporalSourceIdentity>,
    generation: u64,
    requests: Arc<[EffectTemporalFrameRequest]>,
    frames: HashMap<EffectTemporalFrameRequest, EffectFrameTileF32>,
    retained_coverage_bytes: usize,
}

impl PreparedTemporalFrameSet {
    /// Transfer the validated request/tile pairs without copying pixels. The
    /// map has no iteration-order contract; ordered consumers use requests().
    pub fn into_frames(
        self,
    ) -> impl ExactSizeIterator<Item = (EffectTemporalFrameRequest, EffectFrameTileF32)> {
        self.frames.into_iter()
    }

    /// Freeze one completely resolved demand batch.
    pub fn prepare(
        source_identity: EffectTemporalSourceIdentity,
        batch: EffectTemporalFrameDemandBatch,
        resolved: impl IntoIterator<Item = (EffectTemporalFrameRequest, EffectFrameTileF32)>,
    ) -> Result<Self, PreparedTemporalFrameSetError> {
        Self::prepare_inner(Some(source_identity), batch, resolved)
    }

    /// Freeze validated tiles for invocation-local input execution or transfer.
    /// Session output execution still requires a complete source identity.
    pub fn prepare_uncached(
        batch: EffectTemporalFrameDemandBatch,
        resolved: impl IntoIterator<Item = (EffectTemporalFrameRequest, EffectFrameTileF32)>,
    ) -> Result<Self, PreparedTemporalFrameSetError> {
        Self::prepare_inner(None, batch, resolved)
    }

    fn prepare_inner(
        source_identity: Option<EffectTemporalSourceIdentity>,
        batch: EffectTemporalFrameDemandBatch,
        resolved: impl IntoIterator<Item = (EffectTemporalFrameRequest, EffectFrameTileF32)>,
    ) -> Result<Self, PreparedTemporalFrameSetError> {
        let expected = batch.requests.iter().copied().collect::<HashSet<_>>();
        let mut frames = HashMap::with_capacity(expected.len());
        for (request, tile) in resolved {
            if request.generation != batch.generation {
                return Err(PreparedTemporalFrameSetError::GenerationMismatch {
                    expected: batch.generation,
                    actual: request.generation,
                });
            }
            if !expected.contains(&request) {
                return Err(PreparedTemporalFrameSetError::UnexpectedRequest { request });
            }
            validate_provider_tile(&tile, request).map_err(|error| {
                PreparedTemporalFrameSetError::InvalidTile {
                    request: Box::new(request),
                    reason: error.to_string(),
                }
            })?;
            if frames.insert(request, tile).is_some() {
                return Err(PreparedTemporalFrameSetError::DuplicateRequest { request });
            }
        }
        if let Some(request) =
            batch.requests.iter().copied().find(|request| !frames.contains_key(request))
        {
            return Err(PreparedTemporalFrameSetError::MissingRequest { request });
        }
        Ok(Self {
            source_identity,
            generation: batch.generation,
            requests: batch.requests,
            frames,
            retained_coverage_bytes: batch.coverage_bytes,
        })
    }

    /// Scheduler generation bound to this immutable set.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact requests proven complete by construction.
    pub fn requests(&self) -> &[EffectTemporalFrameRequest] {
        &self.requests
    }

    /// Number of retained source tiles.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether no source tile is retained.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Exact immutable Float32 coverage retained by this set.
    pub const fn retained_coverage_bytes(&self) -> usize {
        self.retained_coverage_bytes
    }
}

impl EffectTemporalFrameProvider for PreparedTemporalFrameSet {
    fn source_identity(
        &self,
    ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
        self.source_identity
            .ok_or_else(|| EffectTemporalFrameProviderError::Unavailable {
                reason: "invocation-local Source has no temporal cache identity".into(),
            })
    }

    fn retained_coverage_bytes(&self) -> usize {
        self.retained_coverage_bytes()
    }

    fn copy_frame(
        &mut self,
        request: EffectTemporalFrameRequest,
        cancellation: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        if cancellation.is_canceled() {
            return Err(EffectTemporalFrameProviderError::Canceled);
        }
        if request.generation != self.generation {
            return Err(EffectTemporalFrameProviderError::Unavailable {
                reason: format!(
                    "prepared temporal set belongs to generation {}, not {}",
                    self.generation, request.generation
                ),
            });
        }
        if !destination.is_empty() {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: "temporal destination was not empty at the provider seam".to_owned(),
            });
        }
        let requested_roi = request.input_roi.region();
        let mut covering_frames = self.frames.iter().filter(|(prepared, tile)| {
            prepared.generation == request.generation
                && prepared.time == request.time
                && prepared.frame_extent == request.frame_extent
                && prepared.sampling == request.sampling
                && prepared.precision == request.precision
                && roi_contains(tile.roi, requested_roi)
        });
        let (_, covering) = covering_frames.next().ok_or_else(|| {
            EffectTemporalFrameProviderError::Unavailable {
                reason: format!(
                    "prepared temporal set does not cover request at {} / {} with ROI {:?}",
                    request.time.numerator(),
                    request.time.denominator(),
                    requested_roi
                ),
            }
        })?;
        if covering_frames.next().is_some() {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: "prepared temporal set contains ambiguous overlapping coverage".to_owned(),
            });
        }
        copy_tile_region(covering, requested_roi, cancellation, destination)
    }
}

/// Invalid or incomplete input while freezing a temporal frame set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreparedTemporalFrameSetError {
    /// A resolved request belongs to another scheduler generation.
    #[error("temporal frame generation mismatch: expected {expected}, received {actual}")]
    GenerationMismatch {
        /// Batch generation.
        expected: u64,
        /// Resolved request generation.
        actual: u64,
    },
    /// The adapter returned a request the compiled graph never demanded.
    #[error("temporal frame set contains an unrequested dependency: {request:?}")]
    UnexpectedRequest {
        /// Unexpected exact request.
        request: EffectTemporalFrameRequest,
    },
    /// The adapter returned the same exact request more than once.
    #[error("temporal frame set contains duplicate dependency: {request:?}")]
    DuplicateRequest {
        /// Duplicated exact request.
        request: EffectTemporalFrameRequest,
    },
    /// A graph demand was not resolved.
    #[error("temporal frame set is missing dependency: {request:?}")]
    MissingRequest {
        /// Missing exact request.
        request: EffectTemporalFrameRequest,
    },
    /// A resolved tile did not exactly satisfy its request.
    #[error("invalid tile for temporal request {request:?}: {reason}")]
    InvalidTile {
        /// Request the tile claimed to satisfy.
        request: Box<EffectTemporalFrameRequest>,
        /// Exact validation failure.
        reason: String,
    },
}

/// One host auxiliary raster demanded by an exact temporal evaluation context.
///
/// Two Echo taps may reuse the same compiled slot number in different
/// contexts. The context's own author time is part of the request, so each tap
/// is materialized from its own instant instead of sharing one raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectTemporalAuxiliaryRequest {
    generation: u64,
    context_time: TimelineTime,
    frame_seed: i64,
    slot: u32,
    extent: EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
}

impl EffectTemporalAuxiliaryRequest {
    /// Scheduler generation that owns this raster.
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Exact author time of the evaluation context that reads this slot.
    pub const fn context_time(self) -> TimelineTime {
        self.context_time
    }

    /// Deterministic frame seed of that same context.
    pub const fn frame_seed(self) -> i64 {
        self.frame_seed
    }

    /// Graph-declared external slot.
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Complete authored raster extent.
    pub const fn extent(self) -> EffectFrameExtent {
        self.extent
    }

    /// Declared sample representation of the delivered raster.
    pub const fn format(self) -> crate::EffectValueFormat {
        self.format
    }

    /// Original sample shape and X/Y density of the raster.
    pub const fn sampling(self) -> mondrian_core::ImageSampling {
        self.sampling
    }
}

/// Adapter that delivers complete auxiliary rasters per evaluation context.
///
/// Unlike [`EffectTemporalFrameProvider`], this seam never copies a subregion:
/// an auxiliary raster is sampled by normalized `uv`, so the kernel needs the
/// complete authored image. Implementations must not decode, convert color, or
/// allocate hidden state here; production freezes the rasters first.
pub trait EffectTemporalAuxiliaryProvider {
    /// Complete immutable identity of every raster this provider can deliver.
    fn source_identity(&self) -> EffectTemporalSourceIdentity;

    /// Exact immutable bytes retained by the frozen rasters.
    fn retained_coverage_bytes(&self) -> usize;

    /// Authored extent of one slot, or `None` when this provider has no raster.
    fn auxiliary_image(
        &self,
        context_time: TimelineTime,
        slot: u32,
    ) -> Option<(
        EffectFrameExtent,
        mondrian_core::ImageSampling,
        crate::EffectValueFormat,
    )>;

    /// Copy exactly one complete raster in row-major order.
    fn copy_auxiliary(
        &mut self,
        request: EffectTemporalAuxiliaryRequest,
        cancellation: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError>;
}

/// A fully resolved immutable auxiliary batch.
///
/// Construction validates each supplied raster and rejects duplicate keys.
/// The executor checks completeness against its own frozen demands before DSP.
#[derive(Debug, Clone)]
pub struct PreparedTemporalAuxiliarySet {
    source_identity: EffectTemporalSourceIdentity,
    generation: u64,
    rasters: Arc<HashMap<(TimelineTime, u32), crate::EffectFloatFrame>>,
    retained_coverage_bytes: usize,
}

impl PreparedTemporalAuxiliarySet {
    /// Freeze one completely resolved auxiliary demand set.
    pub fn prepare(
        source_identity: EffectTemporalSourceIdentity,
        generation: u64,
        resolved: impl IntoIterator<Item = (EffectTemporalAuxiliaryRequest, crate::EffectFloatFrame)>,
    ) -> Result<Self, PreparedTemporalAuxiliarySetError> {
        let mut rasters = HashMap::new();
        let mut retained = 0usize;
        let mut digest = Sha256::new();
        digest.update(b"mondrian.effect-temporal-auxiliary-pixels.v1");
        digest.update(source_identity.semantic_fingerprint());
        digest.update(generation.to_le_bytes());
        for (request, frame) in resolved {
            if request.generation != generation {
                return Err(PreparedTemporalAuxiliarySetError::GenerationMismatch {
                    expected: generation,
                    actual: request.generation,
                });
            }
            if frame.extent() != request.extent {
                return Err(PreparedTemporalAuxiliarySetError::ExtentMismatch {
                    slot: request.slot,
                    expected: request.extent,
                    actual: frame.extent(),
                });
            }
            if frame.format() != request.format || frame.sampling() != request.sampling {
                return Err(PreparedTemporalAuxiliarySetError::FormatMismatch {
                    slot: request.slot,
                });
            }
            retained = retained
                .checked_add(frame.retained_bytes())
                .ok_or(PreparedTemporalAuxiliarySetError::SizeOverflow)?;
            hash_time(&mut digest, request.context_time);
            digest.update(request.slot.to_le_bytes());
            digest.update(request.frame_seed.to_le_bytes());
            digest.update(frame.extent().width().to_le_bytes());
            digest.update(frame.extent().height().to_le_bytes());
            let par = frame.sampling().sample_aspect_ratio();
            digest.update(par.numerator().to_le_bytes());
            digest.update(par.denominator().to_le_bytes());
            for scale in frame.sampling().render_scale() {
                digest.update(scale.num.to_le_bytes());
                digest.update(scale.den.to_le_bytes());
            }
            let mut staging = [0_u8; 4096];
            for band in frame.pixels().chunks(256) {
                for (bytes, channel) in staging.chunks_exact_mut(4).zip(band.iter().flatten()) {
                    bytes.copy_from_slice(&channel.to_bits().to_le_bytes());
                }
                digest.update(&staging[..band.len() * 16]);
            }
            if rasters.insert((request.context_time, request.slot), frame).is_some() {
                return Err(PreparedTemporalAuxiliarySetError::DuplicateRaster {
                    slot: request.slot,
                });
            }
        }
        Ok(Self {
            source_identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
                digest.finalize().into(),
            ),
            generation,
            rasters: Arc::new(rasters),
            retained_coverage_bytes: retained,
        })
    }

    /// Exact number of retained rasters.
    pub fn len(&self) -> usize {
        self.rasters.len()
    }

    /// Whether no raster is retained.
    pub fn is_empty(&self) -> bool {
        self.rasters.is_empty()
    }
}

impl EffectTemporalAuxiliaryProvider for PreparedTemporalAuxiliarySet {
    fn source_identity(&self) -> EffectTemporalSourceIdentity {
        self.source_identity
    }

    fn retained_coverage_bytes(&self) -> usize {
        self.retained_coverage_bytes
    }

    fn auxiliary_image(
        &self,
        context_time: TimelineTime,
        slot: u32,
    ) -> Option<(
        EffectFrameExtent,
        mondrian_core::ImageSampling,
        crate::EffectValueFormat,
    )> {
        let frame = self.rasters.get(&(context_time, slot))?;
        Some((frame.extent(), frame.sampling(), frame.format()))
    }

    fn copy_auxiliary(
        &mut self,
        request: EffectTemporalAuxiliaryRequest,
        cancellation: &ExecutionCancellationToken,
        destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        if cancellation.is_canceled() {
            return Err(EffectTemporalFrameProviderError::Canceled);
        }
        if request.generation != self.generation {
            return Err(EffectTemporalFrameProviderError::Unavailable {
                reason: format!(
                    "prepared auxiliary set belongs to generation {}, not {}",
                    self.generation, request.generation
                ),
            });
        }
        if !destination.is_empty() {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: "auxiliary destination was not empty at the provider seam".to_owned(),
            });
        }
        let frame = self.rasters.get(&(request.context_time, request.slot)).ok_or(
            EffectTemporalFrameProviderError::Unavailable {
                reason: format!(
                    "prepared auxiliary set has no raster for slot {} at {}",
                    request.slot,
                    request.context_time.numerator()
                ),
            },
        )?;
        if (frame.extent(), frame.sampling(), frame.format())
            != (request.extent, request.sampling, request.format)
        {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: format!(
                    "temporal auxiliary slot {} changed image domain",
                    request.slot
                ),
            });
        }
        for band in frame.pixels().chunks(4096) {
            provider_cancellation_checkpoint(cancellation)?;
            destination.extend_from_slice(band);
        }
        Ok(())
    }
}

/// Invalid or incomplete input while freezing an auxiliary set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreparedTemporalAuxiliarySetError {
    /// A resolved raster belongs to another scheduler generation.
    #[error("temporal auxiliary generation mismatch: expected {expected}, received {actual}")]
    GenerationMismatch {
        /// Batch generation.
        expected: u64,
        /// Resolved raster generation.
        actual: u64,
    },
    /// A raster did not have the extent its request declared.
    #[error("temporal auxiliary slot {slot} delivered {actual:?} but {expected:?} was demanded")]
    ExtentMismatch {
        /// Graph-declared slot.
        slot: u32,
        /// Demanded extent.
        expected: EffectFrameExtent,
        /// Delivered extent.
        actual: EffectFrameExtent,
    },
    /// A raster did not have the declared sample representation.
    #[error("temporal auxiliary slot {slot} delivered an undeclared sample format")]
    FormatMismatch {
        /// Graph-declared slot.
        slot: u32,
    },
    /// The same context and slot were resolved twice.
    #[error("temporal auxiliary slot {slot} was resolved more than once for one context")]
    DuplicateRaster {
        /// Graph-declared slot.
        slot: u32,
    },
    /// The retained raster bytes overflowed the address space.
    #[error("temporal auxiliary retained byte size overflowed")]
    SizeOverflow,
}

/// One auxiliary raster demand, addressed by evaluation context and slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectTemporalAuxiliaryDemand {
    context_time: TimelineTime,
    frame_seed: i64,
    slot: u32,
    format: crate::EffectValueFormat,
}

impl EffectTemporalAuxiliaryDemand {
    /// Bind a host-provided raster's actual grid to this exact demand.
    pub const fn request(
        self,
        generation: u64,
        extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
    ) -> EffectTemporalAuxiliaryRequest {
        EffectTemporalAuxiliaryRequest {
            generation,
            context_time: self.context_time,
            frame_seed: self.frame_seed,
            slot: self.slot,
            extent,
            format: self.format,
            sampling,
        }
    }

    /// Exact author time of the context that reads this slot.
    pub const fn context_time(self) -> TimelineTime {
        self.context_time
    }

    /// Deterministic frame seed of that same context.
    pub const fn frame_seed(self) -> i64 {
        self.frame_seed
    }

    /// Graph-declared external slot.
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Declared sample representation.
    pub const fn format(self) -> crate::EffectValueFormat {
        self.format
    }
}

/// Immutable auxiliary demand set collected from one frozen temporal program.
///
/// Preview and Export resolve exactly these demands, so a per-frame prepare and
/// a range preflight cannot disagree about which instants feed which slot.
#[derive(Debug, Clone)]
pub struct EffectTemporalAuxiliaryDemandBatch {
    generation: u64,
    demands: Arc<[EffectTemporalAuxiliaryDemand]>,
}

impl EffectTemporalAuxiliaryDemandBatch {
    /// Scheduler generation that owns every demand.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact, de-duplicated demands in deterministic evaluation order.
    pub fn demands(&self) -> &[EffectTemporalAuxiliaryDemand] {
        &self.demands
    }

    /// Whether this batch has no auxiliary dependency.
    pub fn is_empty(&self) -> bool {
        self.demands.is_empty()
    }

    /// Distinct slots this batch reads, in ascending order.
    pub fn slots(&self) -> Vec<u32> {
        let mut slots = self.demands.iter().map(|demand| demand.slot).collect::<Vec<_>>();
        slots.sort_unstable();
        slots.dedup();
        slots
    }
}

/// Provider used when a graph declares no auxiliary input.
///
/// It fails closed: any auxiliary demand reaching it is a real contract
/// violation, never a silent zero raster.
pub(crate) struct NoAuxiliaryProvider;

impl EffectTemporalAuxiliaryProvider for NoAuxiliaryProvider {
    fn source_identity(&self) -> EffectTemporalSourceIdentity {
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([0; 32])
    }

    fn retained_coverage_bytes(&self) -> usize {
        0
    }

    fn auxiliary_image(
        &self,
        _context_time: TimelineTime,
        _slot: u32,
    ) -> Option<(
        EffectFrameExtent,
        mondrian_core::ImageSampling,
        crate::EffectValueFormat,
    )> {
        None
    }

    fn copy_auxiliary(
        &mut self,
        request: EffectTemporalAuxiliaryRequest,
        _cancellation: &ExecutionCancellationToken,
        _destination: &mut Vec<[f32; 4]>,
    ) -> Result<(), EffectTemporalFrameProviderError> {
        Err(EffectTemporalFrameProviderError::Unavailable {
            reason: format!(
                "no auxiliary provider was supplied for slot {} at {}",
                request.slot,
                request.context_time.numerator()
            ),
        })
    }
}

/// One completed exact ROI execution.
#[derive(Debug, Clone)]
pub struct EffectTemporalExecutionOutput {
    tile: EffectFrameTileF32,
    cache_identity: Option<[u8; 32]>,
    provider_requests: usize,
    execution_tiles: usize,
    peak_working_bytes: usize,
}

impl EffectTemporalExecutionOutput {
    /// Consume publication metadata and transfer the existing output tile.
    pub fn into_tile(self) -> EffectFrameTileF32 {
        self.tile
    }
    /// Requested output tile.
    pub const fn tile(&self) -> &EffectFrameTileF32 {
        &self.tile
    }

    /// Complete versioned Session identity, when this is a Session output.
    pub const fn cache_identity(&self) -> Option<[u8; 32]> {
        self.cache_identity
    }

    /// Number of exact provider copies performed (zero on a cache hit).
    pub const fn provider_requests(&self) -> usize {
        self.provider_requests
    }

    /// Number of scalar output tiles actually executed (zero on a cache hit or
    /// empty output).
    pub const fn execution_tiles(&self) -> usize {
        self.execution_tiles
    }

    /// Peak scalar working bytes admitted for this execution.
    pub const fn peak_working_bytes(&self) -> usize {
        self.peak_working_bytes
    }
}

/// Why exact temporal/ROI scalar execution failed closed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectTemporalExecutionError {
    /// The exact retained value cannot enter this temporal coverage consumer.
    #[error(transparent)]
    FrameContract(#[from] crate::EffectFloatFrameError),
    /// Demand planning could not represent the exact request.
    #[error(transparent)]
    Demand(#[from] EffectExecutionDemandError),
    /// A bound custom Float32 processor failed without publishing staged pixels.
    #[error(transparent)]
    CustomProcessor(#[from] crate::EffectExecutionError),
    /// Mask Path Stroke layout preparation or application failed.
    #[error(transparent)]
    MaskPathStroke(crate::mask_path_stroke::MaskPathStrokeError),
    /// Particle layout preparation or application failed.
    #[error(transparent)]
    ParticleSystem(crate::particle_system::ParticleError),
    /// A frozen named OCIO processor failed.
    #[error(transparent)]
    OcioColorSpaceTransform(crate::OcioColorSpaceTransformError),
    /// Auto Correct admission or Float32 frame execution failed.
    #[error(transparent)]
    AutoCorrect(crate::AutoCorrectError),
    /// Shadow/Highlight admission or Float32 frame execution failed.
    #[error(transparent)]
    ShadowHighlight(crate::ShadowHighlightError),
    /// Paint Bucket admission or Float32 frame execution failed.
    #[error(transparent)]
    PaintBucket(crate::PaintBucketError),
    /// Pixel Polly admission or Float32 frame execution failed.
    #[error(transparent)]
    PixelPolly(crate::PixelPollyError),
    /// Ball Action admission or Float32 frame execution failed.
    #[error(transparent)]
    BallAction(crate::BallActionError),
    /// Plasma admission or Float32 frame execution failed.
    #[error(transparent)]
    Plasma(crate::PlasmaError),
    /// Vegas admission or Float32 frame execution failed.
    #[error(transparent)]
    Vegas(crate::VegasError),
    /// Paint geometry or tiled coverage could not be materialized.
    #[error("temporal Paint raster failed: {0:?}")]
    Paint(#[from] crate::paint::PaintRasterError),
    /// Liquify geometry or tiled coverage could not be materialized.
    #[error("temporal Liquify raster failed: {0:?}")]
    Liquify(#[from] crate::liquify::LiquifyError),
    #[error(transparent)]
    DeadPixelFixer(#[from] crate::dead_pixel_fixer::DeadPixelFixerError),
    /// Video Collage needs the complete source grid and one address per cell.
    #[error(transparent)]
    VideoCollage(#[from] crate::VideoCollageError),
    /// Invalid water projection, source geometry or accumulation workspace.
    #[error(transparent)]
    Caustics(#[from] crate::CausticsError),
    /// Invalid card grid, projection or index workspace.
    #[error(transparent)]
    CardDance(#[from] crate::CardDanceError),
    /// One definition stage does not admit CPU Float32.
    #[error("effect stage {stage_index} does not admit CPU Float32 temporal execution")]
    ExecutionModeNotAdmitted {
        /// First incompatible definition stage.
        stage_index: usize,
    },
    /// Ordered mutable state requires a future continuity Session.
    #[error("stateful effect execution requires an ordered continuity session")]
    StatefulUnsupported,
    /// Continuity-owned resources cannot enter a random-access execution.
    #[error("effect execution requires continuity-session resource ownership")]
    ContinuityResourceUnsupported,
    /// Unbounded temporal input cannot be materialized by a bounded request.
    #[error("effect execution has unbounded temporal input")]
    UnboundedTemporalInput,
    /// A temporal graph did not match the exact bounded production shape:
    /// Source-fed finite signed taps plus a current-time DAG.
    #[error("temporal graph is outside the admitted production tracer: {reason}")]
    UnsupportedTemporalShape {
        /// Stable fail-closed explanation.
        reason: &'static str,
    },
    /// Evaluating the same prepared Effect stack at an exact sample instant
    /// failed before any pixels were requested.
    #[error("effect graph evaluation at temporal sample {time:?} failed: {reason}")]
    SampleGraphEvaluation {
        /// Exact Clip-domain sample instant.
        time: TimelineTime,
        /// Prepared-program evaluation failure.
        reason: String,
    },
    /// Definition-stage execution contracts changed between exact sample
    /// instants, invalidating stable cross-time stage addressing.
    #[error(
        "effect stage {stage_index} changed its temporal execution contract across sample times"
    )]
    SampledStageContractChanged {
        /// First changed or missing Definition stage.
        stage_index: usize,
    },
    /// The finite time-expanded projection exceeded a hard operational cap.
    #[error("effect temporal program exceeds the {limit} {kind} hard limit")]
    TemporalProgramLimitExceeded {
        /// Stable projection dimension.
        kind: &'static str,
        /// Maximum admitted count.
        limit: usize,
    },
    /// A sampled exact-time graph requires source pixels outside the root
    /// request's already admitted conservative coverage.
    #[error("sampled effect graph at {time:?} requires source coverage outside the root temporal request")]
    SampledSpatialDemandEscaped {
        /// Exact Clip-domain sample instant.
        time: TimelineTime,
    },
    /// Mixed RGB processing domains require a renderer-owned temporal color
    /// Adapter that is not yet provided by this scalar reference.
    #[error("temporal scalar execution requires unresolved color-domain processing")]
    ColorDomainUnsupported,
    /// A graph node has no exact lowering in the bounded scalar executor.
    #[error("temporal scalar execution does not support graph node {node_id:?} ({kind})")]
    UnsupportedGraphNode {
        /// Unsupported compiled node.
        node_id: EffectGraphNodeId,
        /// Stable node-kind label.
        kind: &'static str,
    },
    /// A non-temporal unary operation lacks a Float32 scalar implementation.
    #[error("temporal scalar execution does not support render operation `{op}`")]
    UnsupportedRenderOperation {
        /// Stable operation label.
        op: &'static str,
    },
    /// A finite temporal operation carried invalid runtime values.
    #[error("invalid temporal frame blend: {reason}")]
    InvalidTemporalOperation {
        /// Exact invalid value or arithmetic reason.
        reason: &'static str,
    },
    /// A concrete source or nested Sequence Adapter failed.
    #[error(transparent)]
    Provider(#[from] EffectTemporalFrameProviderError),
    /// A required auxiliary raster was not supplied for this execution.
    #[error("effect temporal execution requires auxiliary slot {slot} at {time:?}")]
    AuxiliaryFrameMissing {
        /// Exact author time of the missing value.
        time: TimelineTime,
        /// Graph-declared external slot.
        slot: u32,
    },
    /// Execution was canceled at a cooperative checkpoint.
    #[error("effect temporal execution was canceled")]
    Canceled,
    /// Tile-local scalar staging, live graph values, kernel scratch, or output
    /// publication exceeded the explicit Session budget before allocation.
    #[error(
        "effect temporal scalar working set requires {required_bytes} bytes, exceeding the {budget_bytes}-byte budget"
    )]
    WorkingSetBudgetExceeded {
        /// Bytes required at the rejected checkpoint.
        required_bytes: usize,
        /// Session-owned limit.
        budget_bytes: usize,
    },
    /// The exact frozen source coverage could not be represented in the
    /// process address space.
    #[error("effect temporal source coverage byte size overflowed")]
    SourceCoverageSizeOverflow,
    /// Prepared Mask geometry or region rasterization failed.
    #[error("effect temporal Mask raster failed: {source}")]
    MaskRasterFailed {
        /// Typed Mask preparation/raster reason.
        #[source]
        source: crate::MaskRasterError,
    },
    /// Deterministic tiling would create an operationally unsafe amount of
    /// scheduler metadata and per-tile overhead.
    #[error("effect temporal scalar schedule exceeds the {limit}-tile hard limit")]
    TileScheduleLimitExceeded {
        /// Maximum tiles admitted for one output request.
        limit: usize,
    },
    /// A planned output ROI was not contained by its exact input region.
    #[error("effect temporal ROI projection is invalid: {reason}")]
    InvalidRoiProjection {
        /// Stable internal contract violation.
        reason: &'static str,
    },
    /// The compiled graph did not produce its declared output.
    #[error("effect temporal graph output is missing")]
    MissingGraphOutput,
    /// A scheduled graph input was not live when its consumer executed.
    #[error("effect temporal graph value {node_id:?} is missing")]
    MissingGraphValue {
        /// Missing compiled graph value.
        node_id: EffectGraphNodeId,
    },
    /// The compiled graph's use-count evidence did not match its schedule.
    #[error("effect temporal graph liveness is invalid: {reason}")]
    InvalidGraphLiveness {
        /// Stable internal contract violation.
        reason: &'static str,
    },
    /// The executor's owned-frame ledger diverged from compiled liveness.
    #[error(
        "effect temporal working-set ledger retained {actual_bytes} bytes; expected {expected_bytes}"
    )]
    WorkingSetLedgerMismatch {
        /// Bytes required by the execution state.
        expected_bytes: usize,
        /// Bytes recorded by the ledger.
        actual_bytes: usize,
    },
}

impl From<crate::EffectProcessorTransientMemoryRefusal> for EffectTemporalExecutionError {
    fn from(refusal: crate::EffectProcessorTransientMemoryRefusal) -> Self {
        Self::WorkingSetBudgetExceeded {
            required_bytes: refusal.required_bytes,
            budget_bytes: refusal.available_bytes,
        }
    }
}

const MAX_TEMPORAL_SCALAR_TILES: usize = 4_096;

/// Collect every source frame required by the bounded finite temporal production
/// tracer without fetching any pixels.
///
/// The admitted graph is deliberately mathematically closed: every
/// `TemporalFrameBlend` reads `Source` directly, while current-time unary
/// branches may fan out and rejoin through Blend or MultiInput nodes. Repeated
/// exact sample times are de-duplicated before the provider sees them. A
/// temporal operation with upstream Effects would require those Effects to be
/// evaluated at each history time, while frame-bound parameters are currently
/// compiled at the output Clip time. Such graphs therefore fail closed instead
/// of silently applying current parameters to historical frames. Current-time
/// Mask nodes are admitted through immutable geometry prepared once for the
/// complete frame extent and rasterized over the exact requested region.
pub fn collect_temporal_frame_demands(
    compiled: &CompiledEffectGraph,
    request: &EffectTemporalExecutionRequest,
) -> Result<EffectTemporalFrameDemandBatch, EffectTemporalExecutionError> {
    let prepared = prepare_temporal_execution_inner(Arc::new(compiled.clone()), request, None)?;
    ensure_temporal_program(&prepared.program)?;
    Ok(prepared.demands)
}

/// Prepare one exact finite temporal execution, reevaluating the same prepared
/// Effect stack whenever a temporal stage samples an effected upstream value.
///
/// This function owns the root and every sampled graph evaluation, so a caller
/// cannot accidentally combine dependencies from different Effect programs.
/// The callback supplies only the deterministic frame seed for each exact
/// Clip-domain sample instant. Stage contracts remain stable authoring
/// obligations; a sampled evaluation that changes them fails closed. Animated
/// parameters and dynamic topology may otherwise produce a distinct compiled
/// graph at every sample time.
pub fn prepare_temporal_frame_execution(
    program: &PreparedEffectProgram,
    request: &EffectTemporalExecutionRequest,
    mut sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    prepare_temporal_frame_execution_with_evaluator(
        request,
        |time| program.evaluate(time).map_err(|error| error.to_string()),
        &mut sample_frame_seed,
    )
}

/// Freeze time dependencies before source readiness. Only time, frame seed and
/// cancellation from `request` are consumed here; no raster demand or coverage
/// is inferred from its output canvas. Bind the actual input plane afterwards.
pub fn prepare_temporal_frame_program(
    program: &PreparedEffectProgram,
    request: &EffectTemporalExecutionRequest,
    mut sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
    let prepared = prepare_exact_frame_program_with_evaluator(
        request,
        |time| program.evaluate(time).map_err(|error| error.to_string()),
        &mut sample_frame_seed,
    )?;
    ensure_temporal_program(&prepared.program)?;
    Ok(prepared)
}

fn prepare_temporal_frame_execution_with_evaluator(
    request: &EffectTemporalExecutionRequest,
    evaluate_graph: impl FnMut(TimelineTime) -> Result<Arc<CompiledEffectGraph>, String>,
    sample_frame_seed: &mut impl FnMut(TimelineTime) -> Result<i64, String>,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    let prepared =
        prepare_exact_frame_execution_with_evaluator(request, evaluate_graph, sample_frame_seed)?;
    ensure_temporal_program(&prepared.program)?;
    Ok(prepared)
}

impl PreparedEffectInput {
    /// Freeze this exact upstream value's time program before its original
    /// source producer binds image geometry. No pixels or DSP are produced.
    pub fn prepare_time_program(
        &self,
        request: &EffectTemporalExecutionRequest,
        mut sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
    ) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
        prepare_exact_frame_program_with_evaluator(
            request,
            |time| self.evaluate(time).map_err(|error| error.to_string()),
            &mut sample_frame_seed,
        )
    }

    /// Bind host-owned values on the same entering graph at every sampled time,
    /// before the producer selects the input image domain.
    pub fn prepare_frame_program_with_binding(
        &self,
        request: &EffectTemporalExecutionRequest,
        mut sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
        mut bind: impl FnMut(
            TimelineTime,
            Arc<CompiledEffectGraph>,
        ) -> Result<Arc<CompiledEffectGraph>, String>,
    ) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
        prepare_exact_frame_program_with_evaluator(
            request,
            |time| {
                bind(
                    time,
                    self.evaluate(time).map_err(|error| error.to_string())?,
                )
            },
            &mut sample_frame_seed,
        )
    }

    /// Prepare the exact entering value using the existing bounded executor.
    /// Ordinary as well as temporal upstream programs are valid here. This
    /// capability selects the original program's upstream value; it does not
    /// relax the separate temporal-only entry points or enable host features.
    pub fn prepare_execution(
        &self,
        request: &EffectTemporalExecutionRequest,
        sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
    ) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
        self.prepare_time_program(request, sample_frame_seed)?
            .bind_image_domain(request)
    }
}

fn prepare_exact_frame_execution_with_evaluator(
    request: &EffectTemporalExecutionRequest,
    evaluate_graph: impl FnMut(TimelineTime) -> Result<Arc<CompiledEffectGraph>, String>,
    sample_frame_seed: &mut impl FnMut(TimelineTime) -> Result<i64, String>,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    prepare_exact_frame_program_with_evaluator(request, evaluate_graph, sample_frame_seed)?
        .bind_image_domain(request)
}

fn prepare_exact_frame_program_with_evaluator(
    request: &EffectTemporalExecutionRequest,
    mut evaluate_graph: impl FnMut(TimelineTime) -> Result<Arc<CompiledEffectGraph>, String>,
    sample_frame_seed: &mut impl FnMut(TimelineTime) -> Result<i64, String>,
) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
    let compiled = evaluate_graph(request.output_time).map_err(|reason| {
        EffectTemporalExecutionError::SampleGraphEvaluation { time: request.output_time, reason }
    })?;
    let mut evaluate_sample = |time| {
        let graph = evaluate_graph(time)?;
        let frame_seed = sample_frame_seed(time)?;
        Ok((graph, frame_seed))
    };
    prepare_temporal_program_inner(compiled, request, Some(&mut evaluate_sample))
}

fn prepare_temporal_execution_inner(
    compiled: Arc<CompiledEffectGraph>,
    request: &EffectTemporalExecutionRequest,
    evaluate_sample: Option<TemporalSampleEvaluator<'_>>,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    prepare_temporal_program_inner(compiled, request, evaluate_sample)?.bind_image_domain(request)
}

fn prepare_temporal_program_inner(
    compiled: Arc<CompiledEffectGraph>,
    request: &EffectTemporalExecutionRequest,
    evaluate_sample: Option<TemporalSampleEvaluator<'_>>,
) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
    if request.cancellation.is_canceled() {
        return Err(EffectTemporalExecutionError::Canceled);
    }
    admit_temporal_scalar(&compiled)?;
    if compiled.domain_plan().requires_conversion() || !compiled.domain_plan().blockers.is_empty() {
        return Err(EffectTemporalExecutionError::ColorDomainUnsupported);
    }
    let window = crate::execution_planning::plan_temporal_window(
        request.output_time,
        temporal_primary_extent(&compiled)?,
    )?;
    ensure_bounded_temporal_window(window)?;
    let (earliest, latest) = finite_temporal_bounds(window)?;
    let program = prepare_temporal_value_program(
        Arc::clone(&compiled),
        request.output_time,
        request.output_frame_seed,
        evaluate_sample,
    )?;
    for &time in program.source_times() {
        if time < earliest || time > latest {
            return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                reason: "time-expanded source sample exceeds the declared temporal extent",
            });
        }
    }
    for context in program.contexts() {
        let window = crate::execution_planning::plan_temporal_window(
            context.time,
            temporal_primary_extent(&context.graph)?,
        )?;
        ensure_bounded_temporal_window(window)?;
    }
    let auxiliary_demands = collect_auxiliary_demands(&program, request.generation)?;
    Ok(PreparedEffectTemporalProgram {
        graph: compiled,
        program: Arc::new(program),
        auxiliary_demands,
    })
}

/// Freeze every auxiliary raster this program reads, addressed by the exact
/// evaluation context that reads it.
///
/// The slot's declared format comes from the compiled node, so a context that
/// reuses a slot number still carries its own author-time identity.
fn collect_auxiliary_demands(
    program: &PreparedTemporalValueProgram,
    generation: u64,
) -> Result<EffectTemporalAuxiliaryDemandBatch, EffectTemporalExecutionError> {
    let mut demands = Vec::new();
    for address in program.ordered_values() {
        let TemporalValueAddress::Auxiliary { context, slot } = *address else {
            continue;
        };
        let context_ref = program.context(context)?;
        let format = context_ref
            .graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match node.kind {
                EffectGraphNodeKind::ExternalInput { slot: declared, format, .. }
                    if declared == slot =>
                {
                    Some(format)
                }
                _ => None,
            })
            .ok_or(EffectTemporalExecutionError::UnsupportedGraphNode {
                node_id: EffectGraphNodeId(0),
                kind: "external_input",
            })?;
        demands.push(EffectTemporalAuxiliaryDemand {
            context_time: context_ref.time,
            frame_seed: context_ref.frame_seed,
            slot,
            format,
        });
    }
    Ok(EffectTemporalAuxiliaryDemandBatch { generation, demands: demands.into() })
}

fn bind_temporal_image_domain(
    frozen: &PreparedEffectTemporalProgram,
    request: &EffectTemporalExecutionRequest,
) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
    if request.cancellation.is_canceled() {
        return Err(EffectTemporalExecutionError::Canceled);
    }
    let compiled = &frozen.graph;
    let program = &frozen.program;
    let demand = compiled.plan_execution_demand(
        request.output_time,
        request.frame_extent,
        request.output_roi,
    )?;
    let window = crate::execution_planning::plan_temporal_window(
        request.output_time,
        temporal_primary_extent(compiled)?,
    )?;
    let (earliest, latest) = finite_temporal_bounds(window)?;
    for context in program.contexts() {
        let sampled = context.graph.plan_execution_demand(
            context.time,
            request.frame_extent,
            request.output_roi,
        )?;
        if !roi_contains(demand.input_roi().region(), sampled.input_roi().region()) {
            return Err(EffectTemporalExecutionError::SampledSpatialDemandEscaped {
                time: context.time,
            });
        }
    }
    let requests = program
        .source_times()
        .iter()
        .copied()
        .map(|time| {
            if time < earliest || time > latest {
                return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                    reason: "time-expanded source sample exceeds the declared temporal extent",
                });
            }
            Ok(EffectTemporalFrameRequest {
                generation: request.generation,
                time,
                frame_extent: demand.frame_extent(),
                sampling: request.sampling,
                input_roi: demand.input_roi(),
                exact_halo: demand.exact_halo(),
                precision: EffectWorkingPrecision::Float32,
            })
        })
        // Keep exact time/contract validation above, but do not ask a source
        // adapter to decode/materialize a frame that supplies no pixels. The
        // scalar executor already treats this demand as empty work.
        .filter(|request| match request {
            Ok(request) => !request.input_roi.region().is_empty(),
            Err(_) => true,
        })
        .collect::<Result<Vec<_>, EffectTemporalExecutionError>>()?;
    let coverage_bytes = requests.iter().try_fold(0usize, |total, request| {
        checked_pixel_count(request.input_roi.region())
            .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>()))
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)
    })?;
    let demands = EffectTemporalFrameDemandBatch {
        generation: request.generation,
        requests: requests.into(),
        coverage_bytes,
    };
    Ok(PreparedEffectTemporalExecution {
        graph: Arc::clone(compiled),
        request: request.clone(),
        program: Arc::clone(program),
        demands,
        auxiliary_demands: frozen.auxiliary_demands.clone(),
    })
}

fn ensure_temporal_program(
    program: &PreparedTemporalValueProgram,
) -> Result<(), EffectTemporalExecutionError> {
    if program.temporal_nodes() == 0 {
        Err(EffectTemporalExecutionError::UnsupportedTemporalShape {
            reason: "graph has no finite temporal operation",
        })
    } else {
        Ok(())
    }
}

fn temporal_primary_extent(
    graph: &CompiledEffectGraph,
) -> Result<crate::EffectTemporalInputExtent, EffectTemporalExecutionError> {
    graph.primary_temporal_input_extent().map_err(|_| {
        EffectTemporalExecutionError::InvalidTemporalOperation {
            reason: "primary temporal extent overflowed",
        }
    })
}

fn finite_temporal_bounds(
    window: crate::EffectTemporalWindow,
) -> Result<(TimelineTime, TimelineTime), EffectTemporalExecutionError> {
    match (window.earliest(), window.latest()) {
        (EffectTemporalBoundary::Finite(earliest), EffectTemporalBoundary::Finite(latest)) => {
            Ok((earliest, latest))
        }
        _ => Err(EffectTemporalExecutionError::UnboundedTemporalInput),
    }
}

#[derive(Debug, Clone)]
struct PreparedScalarTemporalRequest {
    temporal_program: Arc<PreparedTemporalValueProgram>,
    demand: EffectExecutionDemand,
    cache_identity: Option<[u8; 32]>,
    retained_coverage_bytes: usize,
    mask_rasters: HashMap<usize, Arc<PreparedMaskRasterSet>>,
    /// Exact authored byte size of every auxiliary slot this execution reads.
    auxiliary_bytes: HashMap<TemporalValueAddress, usize>,
}
impl PreparedScalarTemporalRequest {
    fn prepare_mask_rasters(
        mut self,
        request: &EffectTemporalExecutionRequest,
        budget: usize,
    ) -> Result<Self, EffectTemporalExecutionError> {
        if self.mask_rasters.is_empty() {
            let mask_bytes =
                self.temporal_program.contexts().iter().try_fold(0usize, |total, context| {
                    let bytes =
                        PreparedMaskRasterSet::required_retained_bytes(context.graph.graph())
                            .map_err(|error| EffectTemporalExecutionError::MaskRasterFailed {
                                source: error,
                            })?;
                    total.checked_add(bytes).ok_or(
                        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                            required_bytes: usize::MAX,
                            budget_bytes: budget,
                        },
                    )
                })?;
            let required_bytes = self.retained_coverage_bytes.checked_add(mask_bytes).ok_or(
                EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: usize::MAX,
                    budget_bytes: budget,
                },
            )?;
            if required_bytes > budget {
                return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes,
                    budget_bytes: budget,
                });
            }
            let mut retained = 0usize;
            for (index, context) in self.temporal_program.contexts().iter().enumerate() {
                let rasters = PreparedMaskRasterSet::prepare(
                    context.graph.graph(),
                    request.frame_extent,
                    &request.cancellation,
                )
                .map_err(|error| {
                    EffectTemporalExecutionError::MaskRasterFailed { source: error }
                })?;
                retained = retained.checked_add(rasters.retained_bytes()).ok_or(
                    EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                        required_bytes: usize::MAX,
                        budget_bytes: budget,
                    },
                )?;
                if !rasters.is_empty() {
                    self.mask_rasters.insert(index, Arc::new(rasters));
                }
            }
            if retained > mask_bytes {
                return Err(EffectTemporalExecutionError::WorkingSetLedgerMismatch {
                    expected_bytes: mask_bytes,
                    actual_bytes: retained,
                });
            }
        }
        Ok(self)
    }

    fn retained_execution_bytes(&self) -> Result<usize, EffectTemporalExecutionError> {
        self.retained_coverage_bytes
            .checked_add(
                self.mask_rasters
                    .values()
                    .map(|rasters| rasters.retained_bytes())
                    .fold(0usize, usize::saturating_add),
            )
            .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: usize::MAX,
            })
    }
}

impl EffectExecutionSession {
    /// Freeze the same time-expanded program on this owner's bounded topology
    /// Session, without borrowing an unknown source image domain.
    pub fn prepare_temporal_frame_program(
        &mut self,
        program: &PreparedEffectProgram,
        request: &EffectTemporalExecutionRequest,
        sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
    ) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
        self.prepare_temporal_frame_program_with_binding(
            program,
            request,
            sample_frame_seed,
            |_, graph| Ok(graph),
        )
    }

    /// Bind host-owned values on the root and at each requested exact author
    /// time, before any sampling edges from that graph are expanded.
    pub fn prepare_temporal_frame_program_with_binding(
        &mut self,
        program: &PreparedEffectProgram,
        request: &EffectTemporalExecutionRequest,
        sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
        bind_graph: impl FnMut(
            TimelineTime,
            Arc<CompiledEffectGraph>,
        ) -> Result<Arc<CompiledEffectGraph>, String>,
    ) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
        let prepared = self.prepare_source_frame_program_with_binding(
            program,
            request,
            sample_frame_seed,
            bind_graph,
        )?;
        ensure_temporal_program(&prepared.program)?;
        Ok(prepared)
    }

    /// Freeze one source picture graph, including any time edges, before pixel-domain admission.
    pub fn prepare_source_frame_program_with_binding(
        &mut self,
        program: &PreparedEffectProgram,
        request: &EffectTemporalExecutionRequest,
        mut sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
        mut bind_graph: impl FnMut(
            TimelineTime,
            Arc<CompiledEffectGraph>,
        ) -> Result<Arc<CompiledEffectGraph>, String>,
    ) -> Result<PreparedEffectTemporalProgram, EffectTemporalExecutionError> {
        self.bind_generation(request.generation());
        prepare_exact_frame_program_with_evaluator(
            request,
            |time| {
                let graph =
                    program.evaluate_with_session(time, self).map_err(|error| error.to_string())?;
                bind_graph(time, graph)
            },
            &mut sample_frame_seed,
        )
    }

    /// Prepare one exact finite temporal execution while retaining every
    /// dynamic topology in this owner-scoped Session.
    ///
    /// The Session never becomes graph authority: root and sampled graphs are
    /// still evaluated from the same immutable [`PreparedEffectProgram`]. It
    /// only supplies bounded topology residency shared with ordinary
    /// single-frame evaluation and later pixel execution.
    pub fn prepare_temporal_frame_execution(
        &mut self,
        program: &PreparedEffectProgram,
        request: &EffectTemporalExecutionRequest,
        mut sample_frame_seed: impl FnMut(TimelineTime) -> Result<i64, String>,
    ) -> Result<PreparedEffectTemporalExecution, EffectTemporalExecutionError> {
        self.bind_generation(request.generation());
        prepare_temporal_frame_execution_with_evaluator(
            request,
            |time| program.evaluate_with_session(time, self).map_err(|error| error.to_string()),
            &mut sample_frame_seed,
        )
    }

    /// Execute a finite temporal, stateless CPU Float32 graph under this
    /// Session's hard working-set grant.
    ///
    /// A request that fits executes as one exact ROI. Otherwise the Session
    /// derives a deterministic, non-overlapping tile schedule from the unique
    /// compiled graph, executes one tile at a time, and publishes only the
    /// completely assembled result. The retained output, tile execution, and
    /// final reference-counted publication share the same byte grant.
    pub fn execute_temporal_f32(
        &mut self,
        compiled: &CompiledEffectGraph,
        request: &EffectTemporalExecutionRequest,
        provider: &mut dyn EffectTemporalFrameProvider,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        let execution =
            prepare_temporal_execution_inner(Arc::new(compiled.clone()), request, None)?;
        self.execute_prepared_temporal_f32(&execution, provider)
    }

    /// Execute one already prepared time-expanded finite temporal program.
    ///
    /// Demand freezing and execution consume the same immutable projection, so
    /// exact-time graph evaluation cannot drift between the two phases.
    pub fn execute_prepared_temporal_f32(
        &mut self,
        execution: &PreparedEffectTemporalExecution,
        provider: &mut dyn EffectTemporalFrameProvider,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        let mut checkpoint = || {
            execution
                .request
                .cancellation
                .is_canceled()
                .then_some(crate::EffectProcessorStopReason::Canceled)
        };
        // Keep this legacy standalone API unobserved. Invocation resolution
        // below borrows the actual owner Control instead of binding a new sink.
        let mut control = crate::EffectProcessorControl::new(&mut checkpoint);
        self.execute_prepared_temporal_f32_with_control(execution, provider, &mut control)
    }

    /// Execute the prepared temporal program with the original task Control.
    /// Its source service, stop reason, deadline and feedback remain borrowed
    /// by this same Session and processor bank for the complete invocation.
    pub fn execute_prepared_temporal_f32_with_control(
        &mut self,
        execution: &PreparedEffectTemporalExecution,
        provider: &mut dyn EffectTemporalFrameProvider,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        self.execute_prepared_temporal_f32_with_auxiliary(
            execution,
            provider,
            &mut NoAuxiliaryProvider,
            control,
        )
    }

    /// Execute the prepared temporal program with explicit auxiliary rasters.
    ///
    /// Auxiliary rasters are addressed by evaluation context, so two Echo taps
    /// that reuse one compiled slot number each read their own author time.
    pub fn execute_prepared_temporal_f32_with_auxiliary(
        &mut self,
        execution: &PreparedEffectTemporalExecution,
        provider: &mut dyn EffectTemporalFrameProvider,
        auxiliary: &mut dyn EffectTemporalAuxiliaryProvider,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        let request = scoped_input_request(&execution.request, control);
        processor_input_checkpoint(&request, control)?;
        let compiled = execution.graph.as_ref();
        let mut sources = ScalarSources::Borrowed(provider);
        let prepared = prepare_temporal_scalar_request(
            compiled,
            &request,
            Arc::clone(&execution.program),
            sources.provider(),
            auxiliary,
            true,
        )?;
        self.bind_generation(request.generation);
        // Dynamic Source requests are not part of the frozen provider's
        // identity. Do not reuse or publish input-only cached pixels.
        let cached = if control.uses_input_service() {
            empty_temporal_output(&request, &prepared)?
        } else {
            self.cached_or_empty_temporal_output(compiled, &request, &prepared)?
        };
        if let Some(output) = cached {
            processor_input_checkpoint(&request, control)?;
            return Ok(output);
        }
        let output = execute_prepared_scalar_on_bank(
            &mut self.processor_execution(),
            control,
            compiled,
            &request,
            sources,
            auxiliary,
            prepared,
        )?;
        processor_input_checkpoint(&request, control)?;
        if !control.uses_input_service() {
            self.publish_temporal_output(compiled, &request, &output);
        }
        Ok(output)
    }

    fn publish_temporal_output(
        &mut self,
        compiled: &CompiledEffectGraph,
        request: &EffectTemporalExecutionRequest,
        output: &EffectTemporalExecutionOutput,
    ) {
        if compiled.output_cache_enabled()
            && !request.cancellation.is_canceled()
            && let Some(identity) = output.cache_identity
        {
            self.put_temporal_output(
                identity,
                EffectTemporalCachedOutput {
                    pixels: Arc::clone(&output.tile.pixels),
                    frame_seed: output.tile.frame_seed,
                },
            );
        }
    }

    /// Execute exactly one finite temporal Float32 ROI without scheduling
    /// additional tiles. This is the scalar tile primitive used by the
    /// adaptive Session executor and its semantic-reference tests.
    ///
    /// The scalar reference retains only the exact input ROI. Coordinate-aware
    /// operations still use complete-frame positions, finite-kernel operations
    /// consume their admitted halo, and full-frame-only operations reject a
    /// partial region. Kernel scratch and every resident graph value are
    /// admitted before allocation. Compiled use counts move last-use values in
    /// place, clone only live fan-out inputs, and release joins immediately.
    #[cfg(test)]
    fn execute_temporal_roi_f32(
        &mut self,
        compiled: &CompiledEffectGraph,
        request: &EffectTemporalExecutionRequest,
        provider: &mut dyn EffectTemporalFrameProvider,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        let mut checkpoint = || {
            request
                .cancellation
                .is_canceled()
                .then_some(crate::EffectProcessorStopReason::Canceled)
        };
        // Keep this legacy standalone API unobserved. Invocation resolution
        // below borrows the actual owner Control instead of binding a new sink.
        let mut control = crate::EffectProcessorControl::new(&mut checkpoint);
        let scoped_request = scoped_input_request(request, &control);
        let request = &scoped_request;
        processor_input_checkpoint(request, &mut control)?;
        let budget = self.max_working_bytes();
        let execution =
            prepare_temporal_execution_inner(Arc::new(compiled.clone()), request, None)?;
        let mut auxiliaries = NoAuxiliaryProvider;
        let prepared = prepare_temporal_scalar_request(
            compiled,
            request,
            Arc::clone(&execution.program),
            provider,
            &auxiliaries,
            true,
        )?;
        self.bind_generation(request.generation);
        if let Some(output) = self.cached_or_empty_temporal_output(compiled, request, &prepared)? {
            return Ok(output);
        }
        let mask_reservation = prepared.temporal_program.contexts().iter().try_fold(
            prepared.retained_coverage_bytes,
            |bytes, context| {
                PreparedMaskRasterSet::required_retained_bytes(context.graph.graph())
                    .map(|retained| bytes.saturating_add(retained))
                    .map_err(|source| EffectTemporalExecutionError::MaskRasterFailed { source })
            },
        )?;
        self.processors.admit_working(budget, mask_reservation)?;
        let prepared = prepared.prepare_mask_rasters(request, budget)?;
        let retained_execution_bytes = prepared.retained_execution_bytes()?;
        let available = budget.checked_sub(retained_execution_bytes).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: retained_execution_bytes,
                budget_bytes: budget,
            },
        )?;
        let mut output = execute_prepared_temporal_tile_f32(
            &mut self.processor_execution(),
            &mut control,
            request,
            ScalarSources::Borrowed(provider),
            &mut auxiliaries,
            prepared,
            available,
        )?;
        output.peak_working_bytes =
            output.peak_working_bytes.saturating_add(retained_execution_bytes);
        processor_input_checkpoint(request, &mut control)?;
        self.publish_temporal_output(compiled, request, &output);
        Ok(output)
    }

    fn cached_or_empty_temporal_output(
        &mut self,
        compiled: &CompiledEffectGraph,
        request: &EffectTemporalExecutionRequest,
        prepared: &PreparedScalarTemporalRequest,
    ) -> Result<Option<EffectTemporalExecutionOutput>, EffectTemporalExecutionError> {
        if compiled.output_cache_enabled()
            && let Some(identity) = prepared.cache_identity
            && let Some(cached) = self.get_temporal_output(&identity)
        {
            let tile = EffectFrameTileF32::from_shared(
                request.output_time,
                prepared.demand.frame_extent(),
                request.sampling,
                prepared.demand.output_roi(),
                cached.frame_seed,
                cached.pixels,
            )?;
            return Ok(Some(EffectTemporalExecutionOutput {
                tile,
                cache_identity: Some(identity),
                provider_requests: 0,
                execution_tiles: 0,
                peak_working_bytes: 0,
            }));
        }
        empty_temporal_output(request, prepared)
    }
}

pub(crate) fn processor_input_checkpoint(
    request: &EffectTemporalExecutionRequest,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<(), EffectTemporalExecutionError> {
    control.checkpoint().map_err(|reason| match reason {
        crate::EffectProcessorStopReason::Canceled
        | crate::EffectProcessorStopReason::FrameReplaced => EffectTemporalExecutionError::Canceled,
        reason => EffectTemporalExecutionError::CustomProcessor(
            crate::EffectExecutionError::CustomProcessorStopped { reason },
        ),
    })?;
    temporal_cancellation_checkpoint(&request.cancellation)
}

fn scoped_input_request(
    request: &EffectTemporalExecutionRequest,
    control: &crate::EffectProcessorControl<'_>,
) -> EffectTemporalExecutionRequest {
    let mut request = request.clone();
    if let Some(deadline) = control.deadline() {
        request.cancellation = request.cancellation.with_deadline(deadline);
    }
    request
}

/// Only an invocation that consumes its frozen inputs may spend their
/// allocations. Public providers and the tiled executor can read them again.
pub(crate) enum ScalarSources<'a> {
    Borrowed(&'a mut dyn EffectTemporalFrameProvider),
    Invocation(PreparedTemporalFrameSet),
}

impl ScalarSources<'_> {
    fn provider(&mut self) -> &mut dyn EffectTemporalFrameProvider {
        match self {
            Self::Borrowed(provider) => *provider,
            Self::Invocation(frames) => frames,
        }
    }

    fn take_exact(&mut self, request: EffectTemporalFrameRequest) -> Option<Vec<[f32; 4]>> {
        let Self::Invocation(frames) = self else {
            return None;
        };
        // One exact key proves unambiguous coverage. The scalar schedule
        // fetches a Source(time) once, then tracks graph fan-out separately.
        // Keep the original admission even when the copy can be elided.
        if frames.source_identity.is_some() || frames.requests() != [request] {
            return None;
        }
        let tile = frames.frames.get(&request)?;
        if !tile.owns_unique_backing() || tile.retained_bytes() != frames.retained_coverage_bytes()
        {
            return None;
        }
        match frames.frames.remove(&request)?.try_into_pixels() {
            Ok(pixels) => Some(pixels),
            Err(shared) => {
                frames.frames.insert(request, shared);
                None
            }
        }
    }
}

pub(crate) fn execute_prepared_input_on_bank(
    execution: &PreparedEffectTemporalExecution,
    sources: ScalarSources<'_>,
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    execute_prepared_input_on_bank_with_auxiliary(
        execution,
        sources,
        &mut NoAuxiliaryProvider,
        scope,
        control,
    )
}

pub(crate) fn execute_prepared_input_on_bank_with_auxiliary<'source, 'aux>(
    execution: &PreparedEffectTemporalExecution,
    mut sources: ScalarSources<'source>,
    auxiliary: &'aux mut dyn EffectTemporalAuxiliaryProvider,
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    let request = scoped_input_request(&execution.request, control);
    processor_input_checkpoint(&request, control)?;
    let compiled = execution.graph.as_ref();
    let prepared = prepare_temporal_scalar_request(
        compiled,
        &request,
        Arc::clone(&execution.program),
        sources.provider(),
        auxiliary,
        false,
    )?;
    if let Some(output) = empty_temporal_output(&request, &prepared)? {
        return Ok(output);
    }
    execute_prepared_scalar_on_bank(
        scope, control, compiled, &request, sources, auxiliary, prepared,
    )
}

fn prepare_temporal_scalar_request(
    compiled: &CompiledEffectGraph,
    request: &EffectTemporalExecutionRequest,
    temporal_program: Arc<PreparedTemporalValueProgram>,
    provider: &dyn EffectTemporalFrameProvider,
    auxiliary: &dyn EffectTemporalAuxiliaryProvider,
    require_cache_identity: bool,
) -> Result<PreparedScalarTemporalRequest, EffectTemporalExecutionError> {
    if request.cancellation.is_canceled() {
        return Err(EffectTemporalExecutionError::Canceled);
    }
    admit_temporal_scalar(compiled)?;
    if compiled.domain_plan().requires_conversion() || !compiled.domain_plan().blockers.is_empty() {
        return Err(EffectTemporalExecutionError::ColorDomainUnsupported);
    }
    // Only values in this time-expanded execution projection contribute,
    // rather than every node of every sampled graph context.
    if !request.frame_extent.is_empty() && !request.output_roi.is_empty() {
        for address in temporal_program.ordered_values() {
            if let TemporalValueAddress::Graph { context, node_id } = *address {
                let graph = &temporal_program.context(context)?.graph;
                let node = graph.graph().node(node_id).ok_or(
                    EffectTemporalExecutionError::UnsupportedGraphNode { node_id, kind: "missing" },
                )?;
                if let EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. }
                | EffectGraphNodeKind::CustomSource { op, .. } = &node.kind
                {
                    crate::execution::admit_render_op_image_scale(op, request.sampling)?;
                }
            }
        }
    }
    let demand = compiled.plan_execution_demand(
        request.output_time,
        request.frame_extent,
        request.output_roi,
    )?;
    ensure_bounded_temporal_window(demand.temporal_window())?;
    let retained_coverage_bytes = provider
        .retained_coverage_bytes()
        .checked_add(auxiliary.retained_coverage_bytes())
        .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: usize::MAX,
        })?;
    // Each auxiliary slot is charged at its authored size, and every distinct
    // (context, slot) value that stays resident is charged again by the
    // schedule, so simultaneously live historical rasters are counted.
    let mut auxiliary_bytes = HashMap::new();
    for &address in temporal_program.ordered_values() {
        let TemporalValueAddress::Auxiliary { context, slot } = address else {
            continue;
        };
        let time = temporal_program.context(context)?.time;
        let (authored, _, _) = auxiliary
            .auxiliary_image(time, slot)
            .ok_or(EffectTemporalExecutionError::AuxiliaryFrameMissing { time, slot })?;
        let bytes = checked_pixel_count(authored)
            .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>()))
            .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: usize::MAX,
            })?;
        auxiliary_bytes.insert(address, bytes);
    }
    let cache_identity = if require_cache_identity {
        Some(temporal_cache_identity(
            compiled,
            request,
            demand.input_roi(),
            provider.source_identity()?,
            temporal_program.fingerprint(),
            (!auxiliary_bytes.is_empty()).then(|| auxiliary.source_identity()),
        ))
    } else {
        None
    };
    Ok(PreparedScalarTemporalRequest {
        temporal_program,
        demand,
        cache_identity,
        retained_coverage_bytes,
        mask_rasters: HashMap::new(),
        auxiliary_bytes,
    })
}

fn empty_temporal_output(
    request: &EffectTemporalExecutionRequest,
    prepared: &PreparedScalarTemporalRequest,
) -> Result<Option<EffectTemporalExecutionOutput>, EffectTemporalExecutionError> {
    if prepared.demand.output_roi().is_empty() || prepared.demand.frame_extent().is_empty() {
        let tile = EffectFrameTileF32::new(
            request.output_time,
            prepared.demand.frame_extent(),
            request.sampling,
            prepared.demand.output_roi(),
            request.output_frame_seed,
            Vec::new(),
        )?;
        return Ok(Some(EffectTemporalExecutionOutput {
            tile,
            cache_identity: prepared.cache_identity,
            provider_requests: 0,
            execution_tiles: 0,
            peak_working_bytes: 0,
        }));
    }
    Ok(None)
}

fn execute_prepared_scalar_on_bank<'source, 'aux>(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    control: &mut crate::EffectProcessorControl<'_>,
    compiled: &CompiledEffectGraph,
    request: &EffectTemporalExecutionRequest,
    mut sources: ScalarSources<'source>,
    auxiliary: &'aux mut dyn EffectTemporalAuxiliaryProvider,
    prepared: PreparedScalarTemporalRequest,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    let budget = scope.working_bytes;
    let mask_reservation = prepared.temporal_program.contexts().iter().try_fold(
        prepared.retained_coverage_bytes,
        |bytes, context| {
            PreparedMaskRasterSet::required_retained_bytes(context.graph.graph())
                .map(|retained| bytes.saturating_add(retained))
                .map_err(|source| EffectTemporalExecutionError::MaskRasterFailed { source })
        },
    )?;
    scope.bank.admit_working(budget, mask_reservation)?;
    let prepared = prepared.prepare_mask_rasters(request, budget)?;
    let direct_working_bytes = temporal_scalar_required_bytes(
        &prepared.temporal_program,
        &prepared.demand,
        &prepared.mask_rasters,
        &prepared.auxiliary_bytes,
        control.processor_parallelism(),
    )?;
    let retained_execution_bytes = prepared.retained_execution_bytes()?;
    let direct_required = retained_execution_bytes
        .checked_add(direct_working_bytes.required_bytes)
        .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: budget,
        })?;
    if direct_required <= budget {
        let mut output = execute_prepared_temporal_tile_f32(
            scope,
            control,
            request,
            sources,
            auxiliary,
            prepared,
            budget - retained_execution_bytes,
        )?;
        output.peak_working_bytes =
            output.peak_working_bytes.saturating_add(retained_execution_bytes);
        return Ok(output);
    }

    execute_tiled_temporal_f32(
        scope,
        control,
        compiled,
        request,
        sources.provider(),
        auxiliary,
        prepared,
        budget,
    )
}

fn execute_prepared_temporal_tile_f32<'source, 'aux>(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    control: &mut crate::EffectProcessorControl<'_>,
    request: &EffectTemporalExecutionRequest,
    sources: ScalarSources<'source>,
    auxiliary: &'aux mut dyn EffectTemporalAuxiliaryProvider,
    prepared: PreparedScalarTemporalRequest,
    working_budget: usize,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    let footprint = temporal_scalar_required_bytes(
        &prepared.temporal_program,
        &prepared.demand,
        &prepared.mask_rasters,
        &prepared.auxiliary_bytes,
        control.processor_parallelism(),
    )?;
    if footprint.required_bytes > working_budget {
        return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: footprint.required_bytes,
            budget_bytes: working_budget,
        });
    }
    let mask_rasters = prepared.mask_rasters.clone();
    let mut evaluator = ScalarTemporalEvaluator::new(
        request,
        prepared.demand.input_roi(),
        prepared.demand.exact_halo(),
        Arc::clone(&prepared.temporal_program),
        mask_rasters,
        sources,
        auxiliary,
        &prepared.auxiliary_bytes,
        working_budget,
    )?;
    let output = evaluator.execute(scope, control, &footprint.pixel_reservations)?;
    processor_input_checkpoint(request, control)?;
    let input_roi = prepared.demand.input_roi().region();
    let output_roi = prepared.demand.output_roi();
    let output_pixel_count = checked_pixel_count(output_roi).ok_or(
        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: evaluator.working.budget,
        },
    )?;
    // The last graph value is uniquely owned. Reuse it only when both the
    // raster and its charged allocation fit the published tile exactly.
    let reuse_output = input_roi == output_roi
        && output.len() == output_pixel_count
        && output.capacity() == output_pixel_count;
    let crop_pixel_count = if reuse_output { 0 } else { output_pixel_count };
    let crop_bytes = crop_pixel_count.checked_mul(std::mem::size_of::<[f32; 4]>()).ok_or(
        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: evaluator.working.budget,
        },
    )?;
    let feedback_bytes = scope.feedback_bytes(control);
    evaluator.working.ensure_transient(crop_bytes.saturating_add(feedback_bytes))?;
    scope.bank.admit_working(
        working_budget,
        evaluator.working.resident_bytes + crop_bytes + feedback_bytes,
    )?;
    evaluator
        .working
        .ensure_transient(crop_bytes + feedback_bytes + scope.bank.counts().1)?;
    let output_pixels = if reuse_output {
        output
    } else {
        let cropped = crop_tile(&output, input_roi, output_roi, &request.cancellation)?;
        drop(output);
        cropped
    };
    let output_seed = request.output_frame_seed;
    let provider_requests = evaluator.provider_requests;
    let peak_working_bytes = evaluator.working.peak;
    drop(evaluator);
    let tile = EffectFrameTileF32::from_shared(
        request.output_time,
        prepared.demand.frame_extent(),
        request.sampling,
        prepared.demand.output_roi(),
        output_seed,
        Arc::new(output_pixels),
    )?;
    Ok(EffectTemporalExecutionOutput {
        tile,
        cache_identity: prepared.cache_identity,
        provider_requests,
        execution_tiles: 1,
        peak_working_bytes,
    })
}

fn execute_tiled_temporal_f32(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    control: &mut crate::EffectProcessorControl<'_>,
    compiled: &CompiledEffectGraph,
    request: &EffectTemporalExecutionRequest,
    provider: &mut dyn EffectTemporalFrameProvider,
    auxiliary: &mut dyn EffectTemporalAuxiliaryProvider,
    prepared: PreparedScalarTemporalRequest,
    budget: usize,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    processor_input_checkpoint(request, control)?;
    let output_roi = prepared.demand.output_roi();
    let output_pixels = checked_pixel_count(output_roi).ok_or(
        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: budget,
        },
    )?;
    let output_bytes = output_pixels.checked_mul(std::mem::size_of::<[f32; 4]>()).ok_or(
        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: budget,
        },
    )?;
    let mask_rasters = prepared.mask_rasters.clone();
    if mask_rasters.values().any(|rasters| rasters.extent() != request.frame_extent) {
        return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "prepared Mask raster extent changed during tiled execution",
        });
    }
    let base_resident_bytes = prepared
        .retained_execution_bytes()?
        .checked_add(output_bytes)
        .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: usize::MAX,
            budget_bytes: budget,
        })?;
    if base_resident_bytes > budget {
        return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: base_resident_bytes,
            budget_bytes: budget,
        });
    }
    let tile_budget = budget - base_resident_bytes;
    let tiles = plan_temporal_tiles(
        compiled,
        request,
        &prepared.temporal_program,
        output_roi,
        base_resident_bytes,
        tile_budget,
        budget,
        &mask_rasters,
        &prepared.auxiliary_bytes,
        control.processor_parallelism(),
    )?;
    scope.bank.admit_working(tile_budget, 0)?;
    let mut assembled = vec![[0.0_f32; 4]; output_pixels];
    let mut provider_requests = 0usize;
    let mut peak_working_bytes = base_resident_bytes;
    let execution_tiles = tiles.len();

    for tile_roi in tiles {
        processor_input_checkpoint(request, control)?;
        let tile_request = EffectTemporalExecutionRequest {
            generation: request.generation,
            continuity: request.continuity,
            output_time: request.output_time,
            output_frame_seed: request.output_frame_seed,
            frame_extent: request.frame_extent,
            sampling: request.sampling,
            output_roi: tile_roi,
            cancellation: request.cancellation.clone(),
        };
        let mut tile_prepared = prepare_temporal_scalar_request(
            compiled,
            &tile_request,
            Arc::clone(&prepared.temporal_program),
            provider,
            auxiliary,
            prepared.cache_identity.is_some(),
        )?;
        if tile_prepared.retained_coverage_bytes != prepared.retained_coverage_bytes {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "temporal provider coverage changed during one tiled execution",
            });
        }
        tile_prepared.mask_rasters = mask_rasters.clone();
        // Internal tiles are one attempt-local implementation detail. They
        // never read or publish output-cache entries: a later cancellation
        // must not leave a partially completed frame represented in the
        // Session cache.
        let tile_output = execute_prepared_temporal_tile_f32(
            scope,
            control,
            &tile_request,
            ScalarSources::Borrowed(provider),
            auxiliary,
            tile_prepared,
            tile_budget,
        )?;
        let required_with_output = base_resident_bytes
            .checked_add(tile_output.peak_working_bytes)
            .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: budget,
            })?;
        if required_with_output > budget {
            return Err(EffectTemporalExecutionError::WorkingSetLedgerMismatch {
                expected_bytes: budget,
                actual_bytes: required_with_output,
            });
        }
        peak_working_bytes = peak_working_bytes.max(required_with_output);
        provider_requests = provider_requests.saturating_add(tile_output.provider_requests);
        stitch_temporal_output_tile(
            &mut assembled,
            output_roi,
            tile_output.tile(),
            &request.cancellation,
        )?;
    }

    processor_input_checkpoint(request, control)?;
    let output_pixels = Arc::new(assembled);
    let tile = EffectFrameTileF32::from_shared(
        request.output_time,
        prepared.demand.frame_extent(),
        request.sampling,
        output_roi,
        request.output_frame_seed,
        output_pixels,
    )?;
    Ok(EffectTemporalExecutionOutput {
        tile,
        cache_identity: prepared.cache_identity,
        provider_requests,
        execution_tiles,
        peak_working_bytes,
    })
}

fn admit_temporal_scalar(
    compiled: &CompiledEffectGraph,
) -> Result<(), EffectTemporalExecutionError> {
    for (stage_index, contract) in compiled.execution_envelope().stages().iter().enumerate() {
        if !contract.execution_modes.contains(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32,
        ) {
            return Err(EffectTemporalExecutionError::ExecutionModeNotAdmitted { stage_index });
        }
    }
    let aggregate = compiled.execution_envelope().aggregate();
    if aggregate.state_model != EffectStateModel::Stateless {
        return Err(EffectTemporalExecutionError::StatefulUnsupported);
    }
    if aggregate.resource_lifetime == EffectResourceLifetime::ContinuitySession {
        return Err(EffectTemporalExecutionError::ContinuityResourceUnsupported);
    }
    let primary_extent = temporal_primary_extent(compiled)?;
    if matches!(primary_extent.past, EffectTemporalSpan::Unbounded)
        || matches!(primary_extent.future, EffectTemporalSpan::Unbounded)
    {
        return Err(EffectTemporalExecutionError::UnboundedTemporalInput);
    }
    Ok(())
}

fn validate_temporal_blend(
    _sample_offset: TimelineTime,
    mix: f32,
) -> Result<(), EffectTemporalExecutionError> {
    if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
        return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
            reason: "mix must be finite and within [0, 1]",
        });
    }
    Ok(())
}

fn temporal_sample_time(
    time: TimelineTime,
    sample_offset: TimelineTime,
) -> Result<TimelineTime, EffectTemporalExecutionError> {
    time.checked_add(sample_offset).map_err(|_| {
        EffectTemporalExecutionError::InvalidTemporalOperation {
            reason: "temporal sample arithmetic overflowed",
        }
    })
}

fn ensure_bounded_temporal_window(
    window: crate::EffectTemporalWindow,
) -> Result<(), EffectTemporalExecutionError> {
    if matches!(window.earliest(), EffectTemporalBoundary::Unbounded)
        || matches!(window.latest(), EffectTemporalBoundary::Unbounded)
    {
        return Err(EffectTemporalExecutionError::UnboundedTemporalInput);
    }
    Ok(())
}

fn stitch_temporal_output_tile(
    assembled: &mut [[f32; 4]],
    output_roi: EffectPixelRoi,
    tile: &EffectFrameTileF32,
    cancellation: &ExecutionCancellationToken,
) -> Result<(), EffectTemporalExecutionError> {
    if !roi_contains(output_roi, tile.roi())
        || checked_pixel_count(tile.roi()) != Some(tile.pixels().len())
        || checked_pixel_count(output_roi) != Some(assembled.len())
    {
        return Err(EffectTemporalExecutionError::InvalidRoiProjection {
            reason: "scheduled temporal tile does not match the assembled output region",
        });
    }
    let output_width = output_roi.width() as usize;
    let local_x = (tile.roi().x() - output_roi.x()) as usize;
    let local_y = (tile.roi().y() - output_roi.y()) as usize;
    let tile_width = tile.roi().width() as usize;
    for row in 0..tile.roi().height() as usize {
        temporal_cancellation_checkpoint(cancellation)?;
        let output_start = (local_y + row) * output_width + local_x;
        let tile_start = row * tile_width;
        assembled[output_start..output_start + tile_width]
            .copy_from_slice(&tile.pixels()[tile_start..tile_start + tile_width]);
    }
    temporal_cancellation_checkpoint(cancellation)?;
    Ok(())
}

/// Validate the executor's projected `TemporalReads::Window` against its plan.
///
/// Returns the current-frame slot index. A length mismatch, invalid plan,
/// missing/extra neighbour or a current slot that is not `None` is a typed
/// graph-liveness failure; the kernel is never allowed to fall back to a
/// current-only correction.
fn validate_auto_correct_temporal_window(
    plan: &crate::AutoCorrectTemporalPlan,
    samples: &[Option<TemporalValueAddress>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
    len: u8,
) -> Result<usize, EffectTemporalExecutionError> {
    if len != plan.len() {
        return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "auto correct temporal window length differs from its plan",
        });
    }
    plan.validate()
        .map_err(|_| EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "auto correct temporal plan is invalid",
        })?;
    let len = usize::from(len);
    let current_index =
        plan.current_index().ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "auto correct temporal plan has no current-frame shift",
        })?;
    for (index, slot) in samples.iter().enumerate() {
        let expects_neighbour = index < len && index != current_index;
        if slot.is_some() != expects_neighbour {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "auto correct temporal window slots do not match its plan",
            });
        }
    }
    Ok(current_index)
}

/// Validate the projected `TemporalReads::Window` against a Shadow/Highlight
/// temporal plan. The Stage-B op reuses the COL-18 bounded window and plan;
/// malformed lengths, plans or slot shapes fail as typed graph-liveness
/// errors before any raster is taken or mutated.
fn validate_shadow_highlight_temporal_window(
    plan: &crate::AutoCorrectTemporalPlan,
    samples: &[Option<TemporalValueAddress>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
    len: u8,
) -> Result<usize, EffectTemporalExecutionError> {
    if len != plan.len() {
        return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "shadow/highlight temporal window length differs from its plan",
        });
    }
    plan.validate()
        .map_err(|_| EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "shadow/highlight temporal plan is invalid",
        })?;
    let len = usize::from(len);
    let current_index =
        plan.current_index().ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "shadow/highlight temporal plan has no current-frame shift",
        })?;
    for (index, slot) in samples.iter().enumerate() {
        let expects_neighbour = index < len && index != current_index;
        if slot.is_some() != expects_neighbour {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "shadow/highlight temporal window slots do not match its plan",
            });
        }
    }
    Ok(current_index)
}

struct ScalarTemporalEvaluator<'a, 'source, 'aux> {
    request: &'a EffectTemporalExecutionRequest,
    input_roi: EffectInputRoi,
    raster_region: EffectRasterRegion,
    exact_halo: Option<EffectRoiHalo>,
    temporal_program: Arc<PreparedTemporalValueProgram>,
    mask_rasters: HashMap<usize, Arc<PreparedMaskRasterSet>>,
    sources: ScalarSources<'source>,
    auxiliary_provider: &'aux mut dyn EffectTemporalAuxiliaryProvider,
    outputs: HashMap<TemporalValueAddress, Vec<[f32; 4]>>,
    remaining_uses: HashMap<TemporalValueAddress, usize>,
    provider_requests: usize,
    auxiliary_bytes: &'a HashMap<TemporalValueAddress, usize>,
    working: ScalarWorkingSet,
}

impl<'a, 'source, 'aux> ScalarTemporalEvaluator<'a, 'source, 'aux> {
    fn new(
        request: &'a EffectTemporalExecutionRequest,
        input_roi: EffectInputRoi,
        exact_halo: Option<EffectRoiHalo>,
        temporal_program: Arc<PreparedTemporalValueProgram>,
        mask_rasters: HashMap<usize, Arc<PreparedMaskRasterSet>>,
        sources: ScalarSources<'source>,
        auxiliary_provider: &'aux mut dyn EffectTemporalAuxiliaryProvider,
        auxiliary_bytes: &'a HashMap<TemporalValueAddress, usize>,
        working_budget: usize,
    ) -> Result<Self, EffectTemporalExecutionError> {
        let input_region = input_roi.region();
        let frame_bytes = checked_pixel_count(input_region)
            .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>()))
            .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: working_budget,
            })?;
        if frame_bytes > working_budget {
            return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: frame_bytes,
                budget_bytes: working_budget,
            });
        }
        let remaining_uses = temporal_program.use_counts().clone();
        let output_capacity = temporal_program.ordered_values().len();
        Ok(Self {
            request,
            input_roi,
            raster_region: EffectRasterRegion::new(
                request.frame_extent.width(),
                request.frame_extent.height(),
                input_region.x(),
                input_region.y(),
                input_region.width(),
                input_region.height(),
            ),
            exact_halo,
            temporal_program,
            mask_rasters,
            sources,
            auxiliary_provider,
            outputs: HashMap::with_capacity(output_capacity),
            remaining_uses,
            provider_requests: 0,
            auxiliary_bytes,
            working: ScalarWorkingSet::new(working_budget, frame_bytes),
        })
    }

    fn execute(
        &mut self,
        scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
        control: &mut crate::EffectProcessorControl<'_>,
        pixel_reservations: &[usize],
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let schedule = self.temporal_program.ordered_values().to_vec();
        for (address, &pixels) in schedule.into_iter().zip(pixel_reservations) {
            let feedback_bytes = scope.feedback_bytes(control);
            let occupied = pixels.saturating_add(feedback_bytes);
            if occupied > self.working.budget {
                return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: occupied,
                    budget_bytes: self.working.budget,
                });
            }
            let admitted = scope.bank.admit_working(self.working.budget, occupied)?;
            self.working.peak = self.working.peak.max(admitted);
            processor_input_checkpoint(self.request, control)?;
            let output = match address {
                TemporalValueAddress::Source(time) => self.fetch_source(time, control)?,
                TemporalValueAddress::Auxiliary { context, slot } => {
                    self.fetch_auxiliary(context, slot, control)?
                }
                TemporalValueAddress::Graph { context, node_id } => {
                    let context_ref = self.temporal_program.context(context)?;
                    let frame_seed = context_ref.frame_seed;
                    let input_stage = control.input_stage_for(&context_ref.graph, node_id);
                    let node = context_ref.graph.graph().node(node_id).cloned().ok_or(
                        EffectTemporalExecutionError::UnsupportedGraphNode {
                            node_id,
                            kind: "missing",
                        },
                    )?;
                    match node.kind {
                        EffectGraphNodeKind::CustomSource { op, domain_contract } => {
                            if domain_contract.output != crate::EffectColorDomain::SceneLinearRgb {
                                return Err(EffectTemporalExecutionError::ColorDomainUnsupported);
                            }
                            if !self.raster_region.is_full_frame() {
                                return Err(
                                    EffectTemporalExecutionError::UnsupportedRenderOperation {
                                        op: render_op_name(&op),
                                    },
                                );
                            }
                            self.working.reserve_frame()?;
                            let len = checked_pixel_count(self.input_roi.region())
                                .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
                            let mut pixels = Vec::new();
                            pixels.try_reserve_exact(len).map_err(|_| {
                                crate::EffectFloatFrameError::AllocationUnavailable {
                                    required_bytes: self.working.frame_bytes,
                                }
                            })?;
                            while pixels.len() < len {
                                processor_input_checkpoint(self.request, control)?;
                                pixels.resize(len.min(pixels.len().saturating_add(4096)), [0.; 4]);
                            }
                            // This bounded executor explicitly consumes finite
                            // Coverage. Stage the producer's declared Float
                            // association, then use the existing checked adapter.
                            let format = crate::execution::source_staging_format(
                                &context_ref.graph,
                                node_id,
                                temporal_coverage_format(),
                                true,
                            )
                            .map_err(|_| {
                                EffectTemporalExecutionError::UnsupportedGraphNode {
                                    node_id,
                                    kind: "source_output_format_not_admitted",
                                }
                            })?;
                            let frame = crate::EffectFloatFrame::from_pixels(
                                EffectFrameExtent::new(
                                    self.raster_region.frame_width(),
                                    self.raster_region.frame_height(),
                                ),
                                format,
                                self.request.sampling,
                                pixels,
                            )?;
                            let role = match &op {
                                crate::EffectRenderOp::Custom {
                                    processor: Some(binding), ..
                                } if binding.image_source_contract().is_some() => {
                                    binding.input_role()
                                }
                                _ => {
                                    return Err(
                                        EffectTemporalExecutionError::UnsupportedGraphNode {
                                            node_id,
                                            kind: "image_source_requires_compiled_provider",
                                        },
                                    )
                                }
                            };
                            control.with_input_stage(None, |control| {
                                self.execute_custom_value(
                                    frame, &op, frame_seed, role, scope, control,
                                )
                            })?
                        }
                        EffectGraphNodeKind::ExternalInput { .. } => {
                            unreachable!(
                                "external input was normalized in the time-expanded schedule"
                            )
                        }
                        EffectGraphNodeKind::AuxiliaryEffect {
                            input: input_id,
                            auxiliary: auxiliary_id,
                            op,
                            sampling,
                            output_matte,
                            ..
                        } => {
                            let input =
                                self.temporal_program.address_for_input(context, input_id)?;
                            let auxiliary =
                                self.temporal_program.address_for_input(context, auxiliary_id)?;
                            let mut output = self.take_value(input)?;
                            let raster = self.take_value(auxiliary)?;
                            let (extent, image_sampling, format) =
                                self.auxiliary_image(auxiliary)?;
                            let frame = crate::EffectFloatFrameView::new(
                                extent,
                                format,
                                image_sampling,
                                &raster,
                            );
                            let raster = crate::AuxiliaryFloatFrame::new(
                                frame,
                                crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                            );
                            let mut checkpoint =
                                || processor_input_checkpoint(self.request, control);
                            let applied = if let crate::EffectRenderOp::VectorBlur { grade } = op {
                                output = self.vector_blur(
                                    output,
                                    Some((raster, sampling)),
                                    grade,
                                    control,
                                )?;
                                true
                            } else if let crate::EffectRenderOp::CameraLensBlur { grade }
                            | crate::EffectRenderOp::DepthBlur {
                                grade: crate::DepthBlurGrade(grade),
                            } = &op
                            {
                                output = self.camera_lens_blur(
                                    output,
                                    Some((raster, sampling)),
                                    **grade,
                                    control,
                                )?;
                                true
                            } else if let crate::EffectRenderOp::SurfaceMap { grade } = &op {
                                output = self.surface_map(
                                    output,
                                    Some((raster, sampling)),
                                    **grade,
                                    control,
                                )?;
                                true
                            } else if let crate::EffectRenderOp::LightingEffects { grade } = &op {
                                output = self.lighting_effects(
                                    output,
                                    Some((raster, sampling)),
                                    **grade,
                                    control,
                                )?;
                                true
                            } else if output_matte
                                && let crate::EffectRenderOp::SetMatte { grade } = op
                            {
                                crate::set_matte::apply_set_matte_auxiliary_region_controlled(
                                    &mut output,
                                    self.raster_region,
                                    raster,
                                    grade,
                                    sampling,
                                    true,
                                    &mut checkpoint,
                                )?
                            } else {
                                crate::auxiliary::apply_auxiliary_effect_f32_region(
                                    &mut output,
                                    self.raster_region,
                                    &op,
                                    raster,
                                    sampling,
                                    &mut checkpoint,
                                )?
                            };
                            if !applied {
                                return Err(
                                    EffectTemporalExecutionError::UnsupportedRenderOperation {
                                        op: render_op_name(&op),
                                    },
                                );
                            }
                            self.working.release_bytes(self.auxiliary_bytes[&auxiliary])?;
                            output
                        }
                        EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                            self.multi_source(context, input, &sources, &effect, control)?
                        }
                        EffectGraphNodeKind::Source => {
                            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                                reason:
                                    "source node was not normalized in the time-expanded schedule",
                            });
                        }
                        EffectGraphNodeKind::UnaryEffect { input, op }
                        | EffectGraphNodeKind::DomainEffect { input, op, .. } => match op {
                            crate::EffectRenderOp::TemporalFrameBlend { sample_offset, mix } => {
                                validate_temporal_blend(sample_offset, mix)?;
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let sample = self.temporal_program.temporal_sample(address).ok_or(
                                    EffectTemporalExecutionError::InvalidGraphLiveness {
                                        reason: "temporal graph value has no expanded sample edge",
                                    },
                                )?;
                                self.temporal_blend(input, sample, mix, control)?
                            }
                            crate::EffectRenderOp::TemporalFrameResample { weight, .. } => {
                                let Some(program::TemporalReads::Resample { first, following }) =
                                    self.temporal_program.temporal_reads(address)
                                else {
                                    return Err(
                                        EffectTemporalExecutionError::InvalidGraphLiveness {
                                            reason: "temporal resample has no planned sample edges",
                                        },
                                    );
                                };
                                if let Some(following) = following {
                                    self.temporal_blend(first, following, weight, control)?
                                } else {
                                    self.take_value(first)?
                                }
                            }
                            crate::EffectRenderOp::TemporalGrain { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let Some(program::TemporalReads::Neighbors(neighbors)) =
                                    self.temporal_program.temporal_reads(address)
                                else {
                                    return Err(
                                        EffectTemporalExecutionError::InvalidGraphLiveness {
                                            reason: "temporal grain value has no planned neighbors",
                                        },
                                    );
                                };
                                self.temporal_grain(input, neighbors, grade, control)?
                            }
                            crate::EffectRenderOp::Deflicker { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let Some(program::TemporalReads::Reference(reference)) =
                                    self.temporal_program.temporal_reads(address)
                                else {
                                    return Err(
                                        EffectTemporalExecutionError::InvalidGraphLiveness {
                                            reason: "deflicker value has no planned reference read",
                                        },
                                    );
                                };
                                self.temporal_deflicker(input, reference, grade, control)?
                            }
                            crate::EffectRenderOp::SimpleWireRemoval {
                                grade,
                                frame_shift: Some(shift),
                            } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let Some(program::TemporalReads::FrameOffsetSample(sample)) =
                                    self.temporal_program.temporal_reads(address)
                                else {
                                    return Err(
                                        EffectTemporalExecutionError::InvalidGraphLiveness {
                                            reason: "simple wire removal value has no planned frame offset read",
                                        },
                                    );
                                };
                                self.temporal_simple_wire_removal(
                                    input, sample, grade, shift, control,
                                )?
                            }
                            crate::EffectRenderOp::AutoCorrectTemporal { grade, plan } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                self.temporal_auto_correct(input, address, grade, plan, control)?
                            }
                            crate::EffectRenderOp::ShadowHighlightTemporal { grade, plan } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                self.temporal_shadow_highlight(
                                    input, address, grade, plan, control,
                                )?
                            }
                            crate::EffectRenderOp::VectorBlur { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                self.vector_blur(pixels, None, grade, control)?
                            }
                            crate::EffectRenderOp::CameraLensBlur { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                self.camera_lens_blur(pixels, None, *grade, control)?
                            }
                            crate::EffectRenderOp::SurfaceMap { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                self.surface_map(pixels, None, *grade, control)?
                            }
                            crate::EffectRenderOp::LightingEffects { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                self.lighting_effects(pixels, None, *grade, control)?
                            }
                            crate::EffectRenderOp::Paint { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                if !self.raster_region.is_full_frame() {
                                    return Err(
                                        EffectTemporalExecutionError::UnsupportedRenderOperation {
                                            op: "paint",
                                        },
                                    );
                                }
                                let extent = self.request.frame_extent;
                                self.working.ensure_transient(
                                    self.working.frame_bytes.saturating_mul(2).saturating_add(
                                        grade.scratch_bytes(extent.width(), extent.height()),
                                    ),
                                )?;
                                grade.render_cpu(
                                    &pixels,
                                    extent,
                                    crate::EffectRasterBounds::from_extent(extent),
                                    self.request.sampling,
                                    &mut || processor_input_checkpoint(self.request, control),
                                )?
                            }
                            crate::EffectRenderOp::Liquify { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                if !self.raster_region.is_full_frame() {
                                    return Err(
                                        EffectTemporalExecutionError::UnsupportedRenderOperation {
                                            op: "liquify",
                                        },
                                    );
                                }
                                let extent = self.request.frame_extent;
                                self.working.ensure_transient(
                                    self.working.frame_bytes.saturating_mul(2).saturating_add(
                                        grade.scratch_bytes(extent.width(), extent.height()),
                                    ),
                                )?;
                                grade.render_cpu(
                                    &pixels,
                                    extent,
                                    crate::EffectRasterBounds::from_extent(extent),
                                    self.request.sampling,
                                    &mut || processor_input_checkpoint(self.request, control),
                                )?
                            }
                            crate::EffectRenderOp::DeadPixelFixer { grade } => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let pixels = self.take_value(input)?;
                                if !self.raster_region.is_full_frame() {
                                    return Err(
                                        EffectTemporalExecutionError::UnsupportedRenderOperation {
                                            op: "dead_pixel_fixer",
                                        },
                                    );
                                }
                                let extent = self.request.frame_extent;
                                self.working.ensure_transient(
                                    self.working.frame_bytes.saturating_mul(2).saturating_add(
                                        grade.scratch_bytes(extent.width(), extent.height()),
                                    ),
                                )?;
                                grade.render_cpu(
                                    &pixels,
                                    extent,
                                    crate::EffectRasterBounds::from_extent(extent),
                                    self.request.sampling,
                                    &mut || processor_input_checkpoint(self.request, control),
                                )?
                            }
                            op => {
                                let input =
                                    self.temporal_program.address_for_input(context, input)?;
                                let mut output = self.take_value(input)?;
                                let scratch_bytes = render_op_f32_scratch_frames(&op)
                                    .checked_mul(self.working.frame_bytes)
                                    .ok_or(
                                        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                                            required_bytes: usize::MAX,
                                            budget_bytes: self.working.budget,
                                        },
                                    )?;
                                self.working.ensure_transient(
                                    scratch_bytes
                                        .saturating_add(
                                            crate::adjustment::render_op_tile_scratch_bytes(
                                                &op,
                                                self.raster_region.width(),
                                                self.raster_region.height(),
                                            ),
                                        )
                                        .saturating_add(scope.feedback_bytes(control)),
                                )?;
                                let execution =
                                    if matches!(op, crate::EffectRenderOp::Custom { .. }) {
                                        if !self.raster_region.is_full_frame() {
                                            Ok(false)
                                        } else {
                                            let frame = crate::EffectFloatFrame::from_pixels(
                                                self.request.frame_extent,
                                                temporal_coverage_format(),
                                                self.request.sampling,
                                                output,
                                            )?;
                                            output = control.with_input_stage(
                                                input_stage,
                                                |control| {
                                                    self.execute_custom_value(
                                                frame,
                                                &op,
                                                frame_seed,
                                                crate::EffectFloatProcessorInputRole::SingleImage,
                                                scope,
                                                control,
                                            )
                                                },
                                            )?;
                                            Ok(true)
                                        }
                                    } else {
                                        apply_render_op_f32_region_controlled(
                                            &mut output,
                                            self.raster_region,
                                            self.request.sampling,
                                            &op,
                                            frame_seed,
                                            &mut || {
                                                processor_input_checkpoint(self.request, control)
                                            },
                                        )
                                        .map_err(|error| {
                                            error.into_execution_error(
                                            EffectTemporalExecutionError::MaskPathStroke,
                                            EffectTemporalExecutionError::ParticleSystem,
                                            EffectTemporalExecutionError::OcioColorSpaceTransform,
                                            EffectTemporalExecutionError::AutoCorrect,
                                            EffectTemporalExecutionError::ShadowHighlight,
                                            EffectTemporalExecutionError::PaintBucket,
                                            EffectTemporalExecutionError::PixelPolly,
                                            EffectTemporalExecutionError::BallAction,
                                            EffectTemporalExecutionError::Plasma,
                                            EffectTemporalExecutionError::Vegas,
                                        )
                                        })
                                    };
                                match execution {
                                    Ok(true) => {}
                                    Ok(false) => {
                                        return Err(
                                    EffectTemporalExecutionError::UnsupportedRenderOperation {
                                        op: render_op_name(&op),
                                    },
                                );
                                    }
                                    Err(error) => return Err(error),
                                }
                                output
                            }
                        },
                        EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity } => {
                            let base = self.temporal_program.address_for_input(context, base)?;
                            let overlay =
                                self.temporal_program.address_for_input(context, overlay)?;
                            let mut base = self.take_value(base)?;
                            let overlay = self.take_value(overlay)?;
                            let blended = blend_rgba_f32_region_controlled(
                                &mut base,
                                &overlay,
                                self.raster_region,
                                opacity,
                                blend_mode,
                                frame_seed,
                                &mut || processor_input_checkpoint(self.request, control),
                            )?;
                            if !blended {
                                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason: "blend inputs do not match the admitted raster region",
                                });
                            }
                            self.working.release_frame()?;
                            base
                        }
                        EffectGraphNodeKind::Mask { input, mask, invert, mask_op } => {
                            let input = self.temporal_program.address_for_input(context, input)?;
                            let mask = self.temporal_program.address_for_input(context, mask)?;
                            let mut output = self.take_value(input)?;
                            let mask_pixels = self.take_value(mask)?;
                            if output.len() != mask_pixels.len() {
                                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason: "Mask input and raster do not cover the same region",
                                });
                            }
                            apply_alpha_mask_f32_region_controlled(
                                &mut output,
                                &mask_pixels,
                                invert,
                                mask_op,
                                &mut || processor_input_checkpoint(self.request, control),
                            )?;
                            self.working.release_frame()?;
                            output
                        }
                        EffectGraphNodeKind::MaskSource { invert, .. } => {
                            let raster = self
                                .mask_rasters
                                .get(&context)
                                .map(Arc::as_ref)
                                .and_then(|rasters| rasters.get(node_id))
                                .ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
                                    reason: "prepared Mask raster is missing for a MaskSource node",
                                })?;
                            if raster.extent() != self.request.frame_extent {
                                return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                                    reason:
                                        "prepared Mask raster extent does not match the request",
                                });
                            }
                            self.working.reserve_frame()?;
                            self.working.ensure_transient(raster.max_scratch_bytes())?;
                            let mut output = raster
                                .rasterize_rgba_f32(
                                    self.input_roi.region(),
                                    &self.request.cancellation,
                                )
                                .map_err(|error| {
                                    EffectTemporalExecutionError::MaskRasterFailed { source: error }
                                })?;
                            if invert {
                                invert_alpha_mask_f32_in_place(&mut output);
                            }
                            output
                        }
                        EffectGraphNodeKind::MaskCombine { left, right, mask_op } => {
                            let left = self.temporal_program.address_for_input(context, left)?;
                            let right = self.temporal_program.address_for_input(context, right)?;
                            let mut output = self.take_value(left)?;
                            let right = self.take_value(right)?;
                            if output.len() != right.len() {
                                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason: "MaskCombine values do not cover the same region",
                                });
                            }
                            combine_alpha_masks_f32_controlled(
                                &mut output,
                                &right,
                                mask_op,
                                &mut || processor_input_checkpoint(self.request, control),
                            )?;
                            self.working.release_frame()?;
                            output
                        }
                        EffectGraphNodeKind::MatteMix { base, graded, matte, amount } => {
                            let base = self.temporal_program.address_for_input(context, base)?;
                            let graded =
                                self.temporal_program.address_for_input(context, graded)?;
                            let matte = self.temporal_program.address_for_input(context, matte)?;
                            let mut output = self.take_value(base)?;
                            let graded = self.take_value(graded)?;
                            let matte = self.take_value(matte)?;
                            if output.len() != graded.len() || output.len() != matte.len() {
                                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason: "MatteMix values do not cover the same region",
                                });
                            }
                            matte_mix_f32_controlled(
                                &mut output,
                                &graded,
                                &matte,
                                amount,
                                &mut || processor_input_checkpoint(self.request, control),
                            )?;
                            self.working.release_frame()?;
                            self.working.release_frame()?;
                            output
                        }
                        EffectGraphNodeKind::PreviewWindow { original, processed, window } => {
                            let original =
                                self.temporal_program.address_for_input(context, original)?;
                            let processed =
                                self.temporal_program.address_for_input(context, processed)?;
                            let mut output = self.take_value(original)?;
                            let processed = self.take_value(processed)?;
                            if output.len() != processed.len() {
                                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason: "Preview window values do not cover the same region",
                                });
                            }
                            let roi = self.input_roi.region();
                            window.apply(
                                &mut output,
                                &processed,
                                roi,
                                self.request.sampling(),
                                &mut || processor_input_checkpoint(self.request, control),
                            )?;
                            self.working.release_frame()?;
                            output
                        }
                        EffectGraphNodeKind::GrainSampleBoxes { input, placement } => {
                            let boxes = placement.boxes().ok_or(
                                EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason: "grain sample display was not bound",
                                },
                            )?;
                            if boxes.extent() != self.request.frame_extent() {
                                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                    reason:
                                        "grain sample boxes require their original decoded grid",
                                });
                            }
                            let input = self.temporal_program.address_for_input(context, input)?;
                            if let TemporalValueAddress::Auxiliary { .. } = input {
                                let (extent, sampling, _) = self.auxiliary_image(input)?;
                                if extent != boxes.extent()
                                    || sampling != self.request.sampling()
                                    || !self.raster_region.is_full_frame()
                                {
                                    return Err(EffectTemporalExecutionError::InvalidRoiProjection { reason: "sample picture does not match the frozen calibration grid" });
                                }
                            }
                            let mut output = self.take_value(input)?;
                            let roi = self.input_roi.region();
                            boxes.apply(&mut output, roi, &mut || {
                                processor_input_checkpoint(self.request, control)
                            })?;
                            output
                        }
                        EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
                            let Some(first) = inputs.first().copied() else {
                                return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                                    reason: "multi-input node has no inputs",
                                });
                            };
                            let first = self.temporal_program.address_for_input(context, first)?;
                            let mut output = self.take_value(first)?;
                            for overlay_id in &inputs[1..] {
                                let overlay = self
                                    .temporal_program
                                    .address_for_input(context, *overlay_id)?;
                                let overlay = self.take_value(overlay)?;
                                let blended = blend_rgba_f32_region_controlled(
                                    &mut output,
                                    &overlay,
                                    self.raster_region,
                                    opacity,
                                    blend_mode,
                                    frame_seed,
                                    &mut || processor_input_checkpoint(self.request, control),
                                )?;
                                if !blended {
                                    return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                                reason:
                                    "multi-input values do not match the admitted raster region",
                            });
                                }
                                self.working.release_frame()?;
                            }
                            output
                        }
                    }
                }
            };
            processor_input_checkpoint(self.request, control)?;
            if self.outputs.insert(address, output).is_some() {
                return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                    reason: "time-expanded schedule produced one value more than once",
                });
            }
        }

        let output_id = self.temporal_program.root();
        let output = self
            .outputs
            .remove(&output_id)
            .ok_or(EffectTemporalExecutionError::MissingGraphOutput)?;
        if !self.outputs.is_empty() {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "compiled use counts left non-output values resident",
            });
        }
        if self.remaining_uses.values().any(|remaining| *remaining != 0) {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "time-expanded use counts retained unconsumed edges",
            });
        }
        if self.working.resident_bytes != self.working.frame_bytes {
            return Err(EffectTemporalExecutionError::WorkingSetLedgerMismatch {
                expected_bytes: self.working.frame_bytes,
                actual_bytes: self.working.resident_bytes,
            });
        }
        Ok(output)
    }

    /// Unary and NoImage values borrow the same original processor bank. The
    /// caller installs the corresponding input binding before this invocation.
    fn execute_custom_value(
        &mut self,
        mut frame: crate::EffectFloatFrame,
        op: &crate::EffectRenderOp,
        frame_seed: i64,
        role: crate::EffectFloatProcessorInputRole,
        scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        processor_input_checkpoint(self.request, control)?;
        let owned_pixel_bytes =
            self.outputs.values().fold(frame.retained_bytes(), |bytes, buffer| {
                bytes.saturating_add(
                    buffer.capacity().saturating_mul(std::mem::size_of::<[f32; 4]>()),
                )
            });
        let caller_owned_bytes = owned_pixel_bytes
            .saturating_add(scope.working_bytes.saturating_sub(self.working.budget));
        let feedback_before = scope.feedback_bytes(control);
        let invoke = match role {
            crate::EffectFloatProcessorInputRole::SingleImage => {
                crate::adjustment::apply_custom_render_op_f32_on_bank
            }
            crate::EffectFloatProcessorInputRole::NoImage
            | crate::EffectFloatProcessorInputRole::NamedImages(_) => {
                crate::adjustment::apply_custom_source_op_f32_on_bank
            }
        };
        let processor_bytes = invoke(
            &mut frame,
            op,
            frame_seed,
            scope,
            caller_owned_bytes,
            control,
        )
        .map_err(|error| match error {
            crate::EffectExecutionError::CustomProcessorStopped {
                reason: crate::EffectProcessorStopReason::Canceled,
            } => EffectTemporalExecutionError::Canceled,
            other => EffectTemporalExecutionError::CustomProcessor(other),
        })?;
        // A completed owned result never causes processor replay or silent
        // alpha clipping. This is the existing finite-Coverage consumer.
        frame = crate::materialize_finite_coverage_controlled(
            frame,
            crate::EffectAlphaConsumer::StraightCoverageOperation,
            &mut || processor_input_checkpoint(self.request, control),
        )?;
        let scratch_bytes = render_op_f32_scratch_frames(op)
            .checked_mul(self.working.frame_bytes)
            .ok_or(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.working.budget,
            })?;
        self.working.ensure_transient(
            scratch_bytes.saturating_add(processor_bytes).saturating_add(feedback_before),
        )?;
        processor_input_checkpoint(self.request, control)?;
        Ok(frame.into_parts().3)
    }

    fn fetch_source(
        &mut self,
        time: TimelineTime,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        processor_input_checkpoint(self.request, control)?;
        let provider_request = EffectTemporalFrameRequest {
            generation: self.request.generation,
            time,
            frame_extent: self.request.frame_extent,
            sampling: self.request.sampling,
            input_roi: self.input_roi,
            exact_halo: self.exact_halo,
            precision: EffectWorkingPrecision::Float32,
        };
        let pixel_count = checked_pixel_count(provider_request.input_roi.region()).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.working.budget,
            },
        )?;
        self.working.reserve_frame()?;
        let pixels = if let Some(pixels) = self.sources.take_exact(provider_request) {
            pixels
        } else {
            let mut pixels = Vec::with_capacity(pixel_count);
            self.sources.provider().copy_frame(
                provider_request,
                &self.request.cancellation,
                &mut pixels,
            )?;
            pixels
        };
        self.provider_requests = self.provider_requests.saturating_add(1);
        processor_input_checkpoint(self.request, control)?;
        if pixels.len() != pixel_count {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: format!(
                    "provider copied {} pixels but ROI requires {pixel_count}",
                    pixels.len()
                ),
            }
            .into());
        }
        Ok(pixels)
    }

    fn fetch_auxiliary(
        &mut self,
        context: usize,
        slot: u32,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        processor_input_checkpoint(self.request, control)?;
        let context_ref = self.temporal_program.context(context)?;
        let declared_format = context_ref
            .graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match node.kind {
                EffectGraphNodeKind::ExternalInput { slot: declared, format, .. }
                    if declared == slot =>
                {
                    Some(format)
                }
                _ => None,
            })
            .ok_or(EffectTemporalExecutionError::UnsupportedGraphNode {
                node_id: EffectGraphNodeId(0),
                kind: "external_input",
            })?;
        let address = TemporalValueAddress::Auxiliary { context, slot };
        let (authored, sampling, format) = self.auxiliary_image(address)?;
        if format != declared_format {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: format!(
                    "temporal auxiliary slot {slot} does not match its declared format"
                ),
            }
            .into());
        }
        let pixel_count = checked_pixel_count(authored).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.working.budget,
            },
        )?;
        let bytes = pixel_count.checked_mul(std::mem::size_of::<[f32; 4]>()).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.working.budget,
            },
        )?;
        self.working.reserve_bytes(bytes)?;
        let request = EffectTemporalAuxiliaryRequest {
            generation: self.request.generation,
            context_time: context_ref.time,
            frame_seed: context_ref.frame_seed,
            slot,
            extent: authored,
            format,
            sampling,
        };
        let mut pixels = Vec::with_capacity(pixel_count);
        self.auxiliary_provider
            .copy_auxiliary(request, &self.request.cancellation, &mut pixels)?;
        processor_input_checkpoint(self.request, control)?;
        if pixels.len() != pixel_count {
            return Err(EffectTemporalFrameProviderError::InvalidTile {
                reason: format!(
                    "auxiliary provider copied {} pixels but the raster requires {pixel_count}",
                    pixels.len()
                ),
            }
            .into());
        }
        Ok(pixels)
    }

    fn auxiliary_image(
        &self,
        address: TemporalValueAddress,
    ) -> Result<
        (
            EffectFrameExtent,
            mondrian_core::ImageSampling,
            crate::EffectValueFormat,
        ),
        EffectTemporalExecutionError,
    > {
        let TemporalValueAddress::Auxiliary { context, slot } = address else {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "temporal auxiliary raster must be a host input",
            });
        };
        let time = self.temporal_program.context(context)?.time;
        self.auxiliary_provider
            .auxiliary_image(time, slot)
            .ok_or(EffectTemporalExecutionError::AuxiliaryFrameMissing { time, slot })
    }

    fn vector_blur(
        &mut self,
        pixels: Vec<[f32; 4]>,
        auxiliary: Option<(crate::AuxiliaryFloatFrame<'_>, crate::AuxiliarySampling)>,
        grade: crate::VectorBlurGrade,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::UnsupportedRenderOperation {
                op: "vector_blur",
            });
        }
        if grade.is_identity() {
            return Ok(pixels);
        }
        let extent = self.request.frame_extent;
        self.working.ensure_transient(
            self.working
                .frame_bytes
                .saturating_add(crate::GlassHeightPlan::scratch_bytes(extent)),
        )?;
        let view = crate::EffectFloatFrameView::new(
            extent,
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            self.request.sampling,
            &pixels,
        );
        crate::vector_blur::blur_pixels(view, extent, auxiliary, grade, &mut || {
            processor_input_checkpoint(self.request, control)
        })
    }

    fn camera_lens_blur(
        &mut self,
        pixels: Vec<[f32; 4]>,
        auxiliary: Option<(crate::AuxiliaryFloatFrame<'_>, crate::AuxiliarySampling)>,
        grade: crate::CameraLensBlurGrade,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::UnsupportedRenderOperation {
                op: "camera_lens_blur",
            });
        }
        if grade.is_identity() {
            return Ok(pixels);
        }
        let extent = self.request.frame_extent;
        self.working.ensure_transient(
            self.working.frame_bytes.saturating_add(grade.scratch_bytes(extent)),
        )?;
        let view = crate::EffectFloatFrameView::new(
            extent,
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            self.request.sampling,
            &pixels,
        );
        crate::camera_lens_blur::lens_blur_pixels(
            view,
            extent,
            crate::EffectRasterBounds::from_extent(extent),
            auxiliary,
            grade,
            &mut || processor_input_checkpoint(self.request, control),
        )
    }

    fn surface_map(
        &mut self,
        pixels: Vec<[f32; 4]>,
        environment: Option<(crate::AuxiliaryFloatFrame<'_>, crate::AuxiliarySampling)>,
        grade: crate::surface_map::SurfaceMapGrade,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::UnsupportedRenderOperation {
                op: "surface_map",
            });
        }

        self.working.ensure_transient(self.working.frame_bytes)?;
        let extent = self.request.frame_extent;
        let view = crate::EffectFloatFrameView::new(
            extent,
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            self.request.sampling,
            &pixels,
        );
        crate::surface_map::render_surface(
            view,
            crate::EffectRasterBounds::from_extent(extent),
            environment,
            grade,
            &mut || processor_input_checkpoint(self.request, control),
        )
    }
    fn lighting_effects(
        &mut self,
        pixels: Vec<[f32; 4]>,
        bump: Option<(crate::AuxiliaryFloatFrame<'_>, crate::AuxiliarySampling)>,
        grade: crate::lighting_effects::LightingGrade,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::UnsupportedRenderOperation {
                op: "lighting_effects",
            });
        }
        if grade.is_identity() {
            return Ok(pixels);
        }
        self.working.ensure_transient(self.working.frame_bytes)?;
        let extent = self.request.frame_extent;
        let view = crate::EffectFloatFrameView::new(
            extent,
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            self.request.sampling,
            &pixels,
        );
        crate::lighting_effects::render_lighting(
            view,
            extent,
            crate::EffectRasterBounds::from_extent(extent),
            bump,
            grade,
            &mut || processor_input_checkpoint(self.request, control),
        )
    }

    fn temporal_blend(
        &mut self,
        input: TemporalValueAddress,
        sample: TemporalValueAddress,
        mix: f32,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let mut current = self.take_value(input)?;
        let sample = self.take_value(sample)?;
        if current.len() != sample.len() {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "temporal input frames do not have equal pixel counts",
            });
        }
        mix_temporal_frames_in_place_controlled(&mut current, &sample, mix, &mut || {
            processor_input_checkpoint(self.request, control)
        })?;
        self.working.release_frame()?;
        Ok(current)
    }

    fn multi_source(
        &mut self,
        context: usize,
        input: EffectGraphNodeId,
        sources: &[Option<EffectGraphNodeId>],
        effect: &crate::MultiSourceEffect,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: effect.full_grid_requirement(),
            });
        }
        let primary = self.take_value(self.temporal_program.address_for_input(context, input)?)?;
        let mut images = HashMap::new();
        // Temporal scheduling holds one lease per external address. Ports
        // retain their authored order and can share a lease.
        let ports = crate::multi_source::resolve_sources(sources, |id| {
            let address = self.temporal_program.address_for_input(context, id)?;
            if let std::collections::hash_map::Entry::Vacant(entry) = images.entry(address) {
                let (extent, sampling, format) = self.auxiliary_image(address)?;
                entry.insert((extent, sampling, format, self.take_value(address)?));
            }
            Ok::<_, EffectTemporalExecutionError>(address)
        })?;
        let rasters = ports
            .iter()
            .map(|address| {
                address.map(|address| {
                    let (extent, sampling, format, pixels) = &images[&address];
                    crate::AuxiliaryFloatFrame::new(
                        crate::EffectFloatFrameView::new(*extent, *format, *sampling, pixels),
                        crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                    )
                })
            })
            .collect::<Vec<_>>();
        let frame = crate::EffectFloatFrameView::new(
            self.request.frame_extent(),
            crate::EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            self.request.sampling(),
            &primary,
        );
        self.working.reserve_multi_source(effect, frame.extent(), sources)?;
        let output = effect.apply_controlled(frame, frame.extent(), &rasters, &mut || {
            processor_input_checkpoint(self.request, control)
        })?;
        drop(rasters);
        for (address, image) in images {
            drop(image);
            self.working.release_bytes(self.auxiliary_bytes[&address])?;
        }
        drop(primary);
        self.working.release_frame()?;
        Ok(output)
    }

    fn temporal_grain(
        &mut self,
        input: TemporalValueAddress,
        neighbors: [Option<TemporalValueAddress>; 2],
        grade: crate::grain_temporal::GrainTemporalGrade,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let mut current = self.take_value(input)?;
        let mut frames = [None, None];
        for (slot, address) in frames.iter_mut().zip(neighbors) {
            if let Some(address) = address {
                let sample = self.take_value(address)?;
                if sample.len() != current.len() {
                    return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                        reason: "temporal grain input frames do not have equal pixel counts",
                    });
                }
                *slot = Some(sample);
            }
        }
        grade.apply_controlled(
            &mut current,
            frames.each_ref().map(|frame| frame.as_deref()),
            &mut || processor_input_checkpoint(self.request, control),
        )?;
        for frame in frames.into_iter().flatten() {
            drop(frame);
            self.working.release_frame()?;
        }
        Ok(current)
    }

    /// Apply first-frame colour stabilisation to the complete current raster.
    ///
    /// The reference frame is the exact `start` instant frozen by the value
    /// program. The first frame has no reference read (`None`) and the kernel's
    /// zero offset makes it a bit-identical identity without a second frame.
    /// The kernel polls cancellation before its commit sweep, so a checkpoint
    /// error never publishes a partially adjusted output.
    fn temporal_deflicker(
        &mut self,
        input: TemporalValueAddress,
        reference: Option<TemporalValueAddress>,
        grade: crate::DeflickerGrade,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let mut current = self.take_value(input)?;
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "deflicker requires the complete input raster",
            });
        }
        let reference = match reference {
            Some(address) => {
                let pixels = self.take_value(address)?;
                if pixels.len() != current.len() {
                    return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                        reason: "deflicker input frames do not have equal pixel counts",
                    });
                }
                Some(pixels)
            }
            None => None,
        };
        let width = self.raster_region.frame_width() as usize;
        let height = self.raster_region.frame_height() as usize;
        match crate::apply_deflicker_f32_controlled(
            &mut current,
            reference.as_deref(),
            width,
            height,
            &grade,
            &mut || processor_input_checkpoint(self.request, control),
        ) {
            Ok(_) => {}
            Err(crate::DeflickerControlledError::Checkpoint(error)) => return Err(error),
            Err(crate::DeflickerControlledError::ExtentMismatch { .. }) => {
                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                    reason: "deflicker raster extent does not match the full input grid",
                });
            }
        }
        if reference.is_some() {
            self.working.release_frame()?;
        }
        Ok(current)
    }

    /// Apply Frame Offset to an owned current frame using the exact target-time
    /// sample of the stage-entering value.
    ///
    /// A zero shift still consumes the planned second use but returns the
    /// current frame bit-identically, without reading or mixing any sample
    /// pixel. A nonzero shift runs the same-position Frame Offset kernel in
    /// place and releases the sample frame once. The sample is the entering
    /// value of this stage at `t + frame_shift`; the wire operation is never
    /// applied recursively to it.
    fn temporal_simple_wire_removal(
        &mut self,
        input: TemporalValueAddress,
        sample: TemporalValueAddress,
        grade: crate::SimpleWireRemovalGrade,
        frame_shift: TimelineTime,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let mut current = self.take_value(input)?;
        let sampled = self.take_value(sample)?;
        if !self.raster_region.is_full_frame() {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "simple wire removal requires the complete input raster",
            });
        }
        if sampled.len() != current.len() {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "simple wire removal input frames do not have equal pixel counts",
            });
        }
        if !frame_shift.is_zero() {
            let width = self.raster_region.frame_width() as usize;
            let height = self.raster_region.frame_height() as usize;
            match crate::apply_simple_wire_removal_frame_offset_f32_controlled(
                &mut current,
                &sampled,
                width,
                height,
                &grade,
                &mut || processor_input_checkpoint(self.request, control),
            ) {
                Ok(_) => {}
                Err(crate::SimpleWireRemovalControlledError::Checkpoint(error)) => {
                    return Err(error);
                }
                Err(crate::SimpleWireRemovalControlledError::ExtentMismatch { .. }) => {
                    return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                        reason:
                            "simple wire removal raster extent does not match the full input grid",
                    });
                }
            }
        }
        self.working.release_frame()?;
        Ok(current)
    }

    /// Apply bounded temporal Auto Correct using the planned exact-time window.
    ///
    /// The plan and planned window reads are validated before the current
    /// raster is taken or mutated. Neighbours are taken in chronological plan
    /// order and released after the kernel returns; the current frame remains
    /// the node output. Cancellation returns a typed error with the local
    /// current value dropped, so a partially mutated local is never published.
    fn temporal_auto_correct(
        &mut self,
        input: TemporalValueAddress,
        address: TemporalValueAddress,
        grade: crate::AutoCorrectGrade,
        plan: crate::AutoCorrectTemporalPlan,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let Some(program::TemporalReads::Window { samples, len }) =
            self.temporal_program.temporal_reads(address)
        else {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "auto correct temporal value has no planned window reads",
            });
        };
        let current_index = validate_auto_correct_temporal_window(&plan, &samples, len)?;
        let len = usize::from(len);
        let mut current = self.take_value(input)?;
        let frame_pixels = (self.raster_region.frame_width() as usize)
            .checked_mul(self.raster_region.frame_height() as usize)
            .ok_or(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "auto correct temporal full-frame extent overflowed",
            })?;
        if !self.raster_region.is_full_frame() || current.len() != frame_pixels {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "auto correct temporal smoothing requires the complete input raster",
            });
        }
        let mut neighbours: [Option<Vec<[f32; 4]>>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES] =
            std::array::from_fn(|_| None);
        for (index, slot) in samples.iter().enumerate().take(len) {
            if index == current_index {
                continue;
            }
            let neighbour = slot.ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "auto correct temporal neighbour slot is missing",
            })?;
            let pixels = self.take_value(neighbour)?;
            if pixels.len() != current.len() {
                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                    reason: "auto correct temporal input frames do not have equal pixel counts",
                });
            }
            neighbours[index] = Some(pixels);
        }
        let mut window: [Option<&[[f32; 4]]>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES] =
            [None; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
        for (index, slot) in window.iter_mut().enumerate().take(len) {
            if index != current_index {
                *slot = neighbours[index].as_deref();
            }
        }
        let outcome = crate::auto_correct::apply_auto_correct_temporal_f32_controlled(
            &mut current,
            &window[..len],
            current_index,
            &grade,
            &mut || processor_input_checkpoint(self.request, control),
        );
        match outcome {
            Ok(_changed) => {}
            Err(crate::auto_correct::AutoCorrectTemporalControlledError::Checkpoint(error)) => {
                return Err(error);
            }
            Err(crate::auto_correct::AutoCorrectTemporalControlledError::ExtentMismatch {
                ..
            }) => {
                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                    reason:
                        "auto correct temporal raster extent does not match the full input grid",
                });
            }
            Err(crate::auto_correct::AutoCorrectTemporalControlledError::InvalidWindow(_)) => {
                return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                    reason: "auto correct temporal window is malformed",
                });
            }
            Err(crate::auto_correct::AutoCorrectTemporalControlledError::CountOverflow) => {
                return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                    reason: "auto correct temporal histogram count overflowed",
                });
            }
        }
        for neighbour in neighbours.into_iter().flatten() {
            drop(neighbour);
            self.working.release_frame()?;
        }
        Ok(current)
    }

    /// Apply bounded temporal Shadow/Highlight using the planned exact-time
    /// window.
    ///
    /// The plan and planned window reads are validated before the current
    /// raster is taken or mutated. Neighbours are taken in chronological plan
    /// order and released after the kernel returns; the current frame remains
    /// the node output. Cancellation returns a typed error with the local
    /// current value dropped, so a partially mutated local is never published.
    fn temporal_shadow_highlight(
        &mut self,
        input: TemporalValueAddress,
        address: TemporalValueAddress,
        grade: crate::ShadowHighlightGrade,
        plan: crate::AutoCorrectTemporalPlan,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let Some(program::TemporalReads::Window { samples, len }) =
            self.temporal_program.temporal_reads(address)
        else {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "shadow/highlight temporal value has no planned window reads",
            });
        };
        let current_index = validate_shadow_highlight_temporal_window(&plan, &samples, len)?;
        let len = usize::from(len);
        let mut current = self.take_value(input)?;
        let frame_pixels = (self.raster_region.frame_width() as usize)
            .checked_mul(self.raster_region.frame_height() as usize)
            .ok_or(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "shadow/highlight temporal full-frame extent overflowed",
            })?;
        if !self.raster_region.is_full_frame() || current.len() != frame_pixels {
            return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                reason: "shadow/highlight temporal smoothing requires the complete input raster",
            });
        }
        let mut neighbours: [Option<Vec<[f32; 4]>>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES] =
            std::array::from_fn(|_| None);
        for (index, slot) in samples.iter().enumerate().take(len) {
            if index == current_index {
                continue;
            }
            let neighbour = slot.ok_or(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "shadow/highlight temporal neighbour slot is missing",
            })?;
            let pixels = self.take_value(neighbour)?;
            if pixels.len() != current.len() {
                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                    reason: "shadow/highlight temporal input frames do not have equal pixel counts",
                });
            }
            neighbours[index] = Some(pixels);
        }
        let mut window: [Option<&[[f32; 4]]>; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES] =
            [None; crate::AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
        for (index, slot) in window.iter_mut().enumerate().take(len) {
            if index != current_index {
                *slot = neighbours[index].as_deref();
            }
        }
        let outcome = crate::shadow_highlight::apply_shadow_highlight_temporal_f32_controlled(
            &mut current,
            self.raster_region.frame_width() as usize,
            self.raster_region.frame_height() as usize,
            &window[..len],
            current_index,
            &grade,
            &mut || processor_input_checkpoint(self.request, control),
        );
        match outcome {
            Ok(_changed) => {}
            Err(crate::shadow_highlight::ShadowHighlightTemporalControlledError::Checkpoint(
                error,
            )) => {
                return Err(error);
            }
            Err(
                crate::shadow_highlight::ShadowHighlightTemporalControlledError::ExtentMismatch {
                    ..
                },
            ) => {
                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                    reason:
                        "shadow/highlight temporal raster extent does not match the full input grid",
                });
            }
            Err(
                crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidWindow(_),
            ) => {
                return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                    reason: "shadow/highlight temporal window is malformed",
                });
            }
            Err(crate::shadow_highlight::ShadowHighlightTemporalControlledError::InvalidRaster) => {
                return Err(EffectTemporalExecutionError::InvalidRoiProjection {
                    reason: "shadow/highlight temporal current raster does not match the full input grid",
                });
            }
            Err(crate::shadow_highlight::ShadowHighlightTemporalControlledError::CountOverflow) => {
                return Err(EffectTemporalExecutionError::InvalidTemporalOperation {
                    reason: "shadow/highlight temporal histogram count overflowed",
                });
            }
        }
        for neighbour in neighbours.into_iter().flatten() {
            drop(neighbour);
            self.working.release_frame()?;
        }
        Ok(current)
    }

    fn take_value(
        &mut self,
        address: TemporalValueAddress,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        if !self.outputs.contains_key(&address) {
            return Err(missing_temporal_value(address));
        }
        let remaining = self.remaining_uses.get_mut(&address).ok_or(
            EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "compiled graph value has no use-count evidence",
            },
        )?;
        if *remaining == 0 {
            return Err(EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "compiled graph value was consumed more often than declared",
            });
        }
        *remaining -= 1;
        if *remaining == 0 {
            return self.outputs.remove(&address).ok_or_else(|| missing_temporal_value(address));
        }

        let bytes = self.auxiliary_bytes.get(&address).copied().unwrap_or(self.working.frame_bytes);
        self.working.reserve_bytes(bytes)?;
        self.outputs
            .get(&address)
            .cloned()
            .ok_or_else(|| missing_temporal_value(address))
    }
}

fn missing_temporal_value(address: TemporalValueAddress) -> EffectTemporalExecutionError {
    match address {
        TemporalValueAddress::Graph { node_id, .. } => {
            EffectTemporalExecutionError::MissingGraphValue { node_id }
        }
        TemporalValueAddress::Source(_) | TemporalValueAddress::Auxiliary { .. } => {
            EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "time-expanded source value is missing",
            }
        }
    }
}

struct ScalarWorkingSet {
    budget: usize,
    frame_bytes: usize,
    resident_bytes: usize,
    peak: usize,
}

impl ScalarWorkingSet {
    const fn new(budget: usize, frame_bytes: usize) -> Self {
        Self { budget, frame_bytes, resident_bytes: 0, peak: 0 }
    }

    /// Schedule and execute against the same peak while primary, source
    /// leases, output and temporary geometry or map planes are all live.
    fn reserve_multi_source(
        &mut self,
        effect: &crate::MultiSourceEffect,
        extent: crate::EffectFrameExtent,
        sources: &[Option<EffectGraphNodeId>],
    ) -> Result<(), EffectTemporalExecutionError> {
        let scratch = effect.scratch_bytes::<EffectTemporalExecutionError>(extent, sources)?;
        self.reserve_frame()?;
        self.ensure_transient(scratch)
    }

    fn reserve_frame(&mut self) -> Result<(), EffectTemporalExecutionError> {
        let required = self.resident_bytes.checked_add(self.frame_bytes).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.budget,
            },
        )?;
        if required > self.budget {
            return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: self.budget,
            });
        }
        self.resident_bytes = required;
        self.peak = self.peak.max(required);
        Ok(())
    }

    fn release_frame(&mut self) -> Result<(), EffectTemporalExecutionError> {
        self.release_bytes(self.frame_bytes)
    }

    /// Reserve one value whose exact size is not a primary frame.
    ///
    /// Auxiliary rasters are sampled by normalized `uv`, so their authored
    /// extent, not the primary ROI, decides how many bytes they occupy.
    fn reserve_bytes(&mut self, bytes: usize) -> Result<(), EffectTemporalExecutionError> {
        let required = self.resident_bytes.checked_add(bytes).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.budget,
            },
        )?;
        if required > self.budget {
            return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: self.budget,
            });
        }
        self.resident_bytes = required;
        self.peak = self.peak.max(required);
        Ok(())
    }

    fn release_bytes(&mut self, bytes: usize) -> Result<(), EffectTemporalExecutionError> {
        self.resident_bytes = self.resident_bytes.checked_sub(bytes).ok_or(
            EffectTemporalExecutionError::InvalidGraphLiveness {
                reason: "working-set ledger released a non-resident frame",
            },
        )?;
        Ok(())
    }

    fn ensure_transient(&mut self, bytes: usize) -> Result<(), EffectTemporalExecutionError> {
        let required = self.resident_bytes.checked_add(bytes).ok_or(
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: usize::MAX,
                budget_bytes: self.budget,
            },
        )?;
        if required > self.budget {
            return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: self.budget,
            });
        }
        self.peak = self.peak.max(required);
        Ok(())
    }
}

fn validate_provider_tile(
    tile: &EffectFrameTileF32,
    request: EffectTemporalFrameRequest,
) -> Result<(), EffectTemporalFrameProviderError> {
    if tile.format != temporal_coverage_format() {
        return Err(EffectTemporalFrameProviderError::InvalidTile {
            reason: "temporal coverage requires normalized straight scene-linear Float32"
                .to_owned(),
        });
    }
    if tile.time != request.time {
        return Err(EffectTemporalFrameProviderError::InvalidTile {
            reason: "tile time does not match the exact request".to_owned(),
        });
    }
    if tile.frame_extent != request.frame_extent {
        return Err(EffectTemporalFrameProviderError::InvalidTile {
            reason: "tile frame extent does not match the exact request".to_owned(),
        });
    }
    if tile.sampling != request.sampling {
        return Err(EffectTemporalFrameProviderError::InvalidTile {
            reason: "tile sampling does not match the exact request".to_owned(),
        });
    }
    if tile.roi != request.input_roi.region() {
        return Err(EffectTemporalFrameProviderError::InvalidTile {
            reason: "tile ROI does not match the exact request".to_owned(),
        });
    }
    Ok(())
}

fn temporal_cache_identity(
    compiled: &CompiledEffectGraph,
    request: &EffectTemporalExecutionRequest,
    input_roi: EffectInputRoi,
    source_identity: EffectTemporalSourceIdentity,
    temporal_program_fingerprint: [u8; 32],
    auxiliary_identity: Option<EffectTemporalSourceIdentity>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-temporal-roi-execution.v5");
    hasher.update(compiled.semantic_fingerprint());
    hasher.update(temporal_program_fingerprint);
    hasher.update(source_identity.semantic_fingerprint());
    match auxiliary_identity {
        Some(identity) => {
            hasher.update([1]);
            hasher.update(identity.semantic_fingerprint());
        }
        None => hasher.update([0]),
    }
    hasher.update(request.generation.to_le_bytes());
    hash_time(&mut hasher, request.output_time);
    hasher.update(request.output_frame_seed.to_le_bytes());
    hasher.update(request.frame_extent.width().to_le_bytes());
    hasher.update(request.frame_extent.height().to_le_bytes());
    let par = request.sampling.sample_aspect_ratio();
    hasher.update(par.numerator().to_le_bytes());
    hasher.update(par.denominator().to_le_bytes());
    for scale in request.sampling.render_scale() {
        hasher.update(scale.num.to_le_bytes());
        hasher.update(scale.den.to_le_bytes());
    }
    hash_roi(&mut hasher, request.output_roi);
    match input_roi {
        EffectInputRoi::Exact(roi) => {
            hasher.update([0]);
            hash_roi(&mut hasher, roi);
        }
        EffectInputRoi::ExactFullFrame(roi) => {
            hasher.update([1]);
            hash_roi(&mut hasher, roi);
        }
        EffectInputRoi::UnknownConservativeFullFrame(roi) => {
            hasher.update([2]);
            hash_roi(&mut hasher, roi);
        }
    }
    hasher.update([match request.continuity {
        EffectExecutionContinuity::Continuous => 0,
        EffectExecutionContinuity::Discontinuous => 1,
    }]);
    hasher.finalize().into()
}

fn hash_time(hasher: &mut Sha256, time: TimelineTime) {
    hasher.update(time.numerator().to_le_bytes());
    hasher.update(time.denominator().to_le_bytes());
}

fn hash_roi(hasher: &mut Sha256, roi: EffectPixelRoi) {
    hasher.update(roi.x().to_le_bytes());
    hasher.update(roi.y().to_le_bytes());
    hasher.update(roi.width().to_le_bytes());
    hasher.update(roi.height().to_le_bytes());
}

fn checked_pixel_count(extent: impl PixelExtent + Copy) -> Option<usize> {
    usize::try_from(extent.width())
        .ok()?
        .checked_mul(usize::try_from(extent.height()).ok()?)
}

trait PixelExtent {
    fn width(self) -> u32;
    fn height(self) -> u32;
}

impl PixelExtent for EffectFrameExtent {
    fn width(self) -> u32 {
        self.width()
    }

    fn height(self) -> u32 {
        self.height()
    }
}

impl PixelExtent for EffectPixelRoi {
    fn width(self) -> u32 {
        self.width()
    }

    fn height(self) -> u32 {
        self.height()
    }
}

fn clamp_roi(roi: EffectPixelRoi, extent: EffectFrameExtent) -> EffectPixelRoi {
    let x = roi.x().min(extent.width());
    let y = roi.y().min(extent.height());
    let right = (u64::from(roi.x()) + u64::from(roi.width())).min(u64::from(extent.width()));
    let bottom = (u64::from(roi.y()) + u64::from(roi.height())).min(u64::from(extent.height()));
    EffectPixelRoi::new(
        x,
        y,
        u32::try_from(right.saturating_sub(u64::from(x))).unwrap_or(u32::MAX),
        u32::try_from(bottom.saturating_sub(u64::from(y))).unwrap_or(u32::MAX),
    )
}

fn roi_contains(outer: EffectPixelRoi, inner: EffectPixelRoi) -> bool {
    let outer_right = u64::from(outer.x()) + u64::from(outer.width());
    let outer_bottom = u64::from(outer.y()) + u64::from(outer.height());
    let inner_right = u64::from(inner.x()) + u64::from(inner.width());
    let inner_bottom = u64::from(inner.y()) + u64::from(inner.height());
    inner.x() >= outer.x()
        && inner.y() >= outer.y()
        && inner_right <= outer_right
        && inner_bottom <= outer_bottom
}

fn copy_tile_region(
    tile: &EffectFrameTileF32,
    requested_roi: EffectPixelRoi,
    cancellation: &ExecutionCancellationToken,
    destination: &mut Vec<[f32; 4]>,
) -> Result<(), EffectTemporalFrameProviderError> {
    if !roi_contains(tile.roi, requested_roi) {
        return Err(EffectTemporalFrameProviderError::InvalidTile {
            reason: "prepared source tile does not contain the requested ROI".to_owned(),
        });
    }
    let tile_width = tile.roi.width() as usize;
    let local_x = (requested_roi.x() - tile.roi.x()) as usize;
    let local_y = (requested_roi.y() - tile.roi.y()) as usize;
    for row in 0..requested_roi.height() as usize {
        let start = (local_y + row) * tile_width + local_x;
        let source_row = tile
            .pixels
            .get(start..start + requested_roi.width() as usize)
            .ok_or_else(|| EffectTemporalFrameProviderError::InvalidTile {
                reason: "prepared source tile storage does not cover its declared ROI".to_owned(),
            })?;
        for chunk in source_row.chunks(4_096) {
            provider_cancellation_checkpoint(cancellation)?;
            destination.extend_from_slice(chunk);
        }
    }
    provider_cancellation_checkpoint(cancellation)?;
    Ok(())
}

fn provider_cancellation_checkpoint(
    cancellation: &ExecutionCancellationToken,
) -> Result<(), EffectTemporalFrameProviderError> {
    if cancellation.is_canceled() {
        Err(EffectTemporalFrameProviderError::Canceled)
    } else {
        Ok(())
    }
}

fn crop_tile(
    frame: &[[f32; 4]],
    input_roi: EffectPixelRoi,
    output_roi: EffectPixelRoi,
    cancellation: &ExecutionCancellationToken,
) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
    let input_right = u64::from(input_roi.x()) + u64::from(input_roi.width());
    let input_bottom = u64::from(input_roi.y()) + u64::from(input_roi.height());
    let output_right = u64::from(output_roi.x()) + u64::from(output_roi.width());
    let output_bottom = u64::from(output_roi.y()) + u64::from(output_roi.height());
    if output_roi.x() < input_roi.x()
        || output_roi.y() < input_roi.y()
        || output_right > input_right
        || output_bottom > input_bottom
    {
        return Err(EffectTemporalExecutionError::InvalidRoiProjection {
            reason: "output region is not contained by its planned input region",
        });
    }
    if checked_pixel_count(input_roi) != Some(frame.len()) {
        return Err(EffectTemporalExecutionError::InvalidRoiProjection {
            reason: "input pixel buffer does not match its planned region",
        });
    }
    let mut output = Vec::with_capacity(checked_pixel_count(output_roi).unwrap_or(0));
    let input_width = input_roi.width() as usize;
    let local_x = (output_roi.x() - input_roi.x()) as usize;
    let local_y = (output_roi.y() - input_roi.y()) as usize;
    for row in 0..output_roi.height() as usize {
        temporal_cancellation_checkpoint(cancellation)?;
        let start = (local_y + row) * input_width + local_x;
        output.extend_from_slice(&frame[start..start + output_roi.width() as usize]);
    }
    temporal_cancellation_checkpoint(cancellation)?;
    Ok(output)
}

#[cfg(test)]
fn crop_frame(
    frame: &[[f32; 4]],
    extent: EffectFrameExtent,
    roi: EffectPixelRoi,
    cancellation: &ExecutionCancellationToken,
) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
    crop_tile(frame, extent.full_frame_roi(), roi, cancellation)
}

fn temporal_cancellation_checkpoint(
    cancellation: &ExecutionCancellationToken,
) -> Result<(), EffectTemporalExecutionError> {
    if cancellation.is_canceled() {
        Err(EffectTemporalExecutionError::Canceled)
    } else {
        Ok(())
    }
}

fn mix_straight_rgba(current: [f32; 4], past: [f32; 4], mix: f32) -> [f32; 4] {
    crate::coverage::mix_straight_rgba(current, past, mix)
}

fn mix_temporal_frames_in_place_controlled<E>(
    current: &mut [[f32; 4]],
    past: &[[f32; 4]],
    mix: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for (current_chunk, past_chunk) in current.chunks_mut(4_096).zip(past.chunks(4_096)) {
        checkpoint()?;
        for (current, past) in current_chunk.iter_mut().zip(past_chunk) {
            *current = mix_straight_rgba(*current, *past, mix);
        }
    }
    checkpoint()?;
    Ok(())
}

#[cfg(test)]
fn mix_temporal_frames_controlled<E>(
    current: &[[f32; 4]],
    past: &[[f32; 4]],
    mix: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let mut output = current.to_vec();
    mix_temporal_frames_in_place_controlled(&mut output, past, mix, checkpoint)?;
    Ok(output)
}

pub(crate) fn render_op_name(op: &crate::EffectRenderOp) -> &'static str {
    match op {
        crate::EffectRenderOp::ColorAdjust { .. } => "color_adjust",
        crate::EffectRenderOp::ExposureGrade { .. } => "exposure_grade",
        crate::EffectRenderOp::WhiteBalance { .. } => "white_balance",
        crate::EffectRenderOp::WhiteBalanceWorkbook { .. } => "white_balance_workbook",
        crate::EffectRenderOp::Primaries { .. } => "primaries",
        crate::EffectRenderOp::HdrGrading { .. } => "hdr_grading",
        crate::EffectRenderOp::AscCdl { .. } => "asc_cdl",
        crate::EffectRenderOp::GamutCompression { .. } => "gamut_compression",
        crate::EffectRenderOp::GamutLimiter { .. } => "gamut_limiter",
        crate::EffectRenderOp::HighlightRecovery { .. } => "highlight_recovery",
        crate::EffectRenderOp::ColorCurves { .. } => "color_curves",
        crate::EffectRenderOp::HueSaturationLightness { .. } => "hue_saturation_lightness",
        crate::EffectRenderOp::ChromaKey { .. } => "chroma_key",
        crate::EffectRenderOp::ChromaKeyWorkbook { .. } => "chroma_key_workbook",
        crate::EffectRenderOp::LumaKeyMatte { .. } => "luma_key_matte",
        crate::EffectRenderOp::Qualifier { .. } => "qualifier",
        crate::EffectRenderOp::QualifierKeyer { .. } => "qualifier_keyer",
        crate::EffectRenderOp::ThreeWayColor { .. } => "three_way_color",
        crate::EffectRenderOp::MattePreview { .. } => "matte_preview",
        crate::EffectRenderOp::GaussianBlur { .. } => "gaussian_blur",
        crate::EffectRenderOp::GaussianBlurControlled { .. } => "gaussian_blur_controlled",
        crate::EffectRenderOp::Sharpen { .. } => "sharpen",
        crate::EffectRenderOp::Vignette { .. } => "vignette",
        crate::EffectRenderOp::VignetteControlled { .. } => "vignette_controlled",
        crate::EffectRenderOp::ChromaticAberration { .. } => "chromatic_aberration",
        crate::EffectRenderOp::PrismBlur { .. } => "prism_blur",
        crate::EffectRenderOp::Grain { .. } => "grain",
        crate::EffectRenderOp::FilmGrain { .. } => "film_grain",
        crate::EffectRenderOp::ShadowHighlight { .. } => "shadow_highlight",
        crate::EffectRenderOp::ShadowHighlightTemporal { .. } => "shadow_highlight_temporal",
        crate::EffectRenderOp::ColorCompressor { .. } => "color_compressor",
        crate::EffectRenderOp::GamutMapping { .. } => "gamut_mapping",
        crate::EffectRenderOp::LumetriColor { .. } => "lumetri_color",
        crate::EffectRenderOp::Invert { .. } => "invert",
        crate::EffectRenderOp::BoxBlur { .. } => "box_blur",
        crate::EffectRenderOp::HueSaturation { .. } => "hue_saturation",
        crate::EffectRenderOp::BlackAndWhite { .. } => "black_and_white",
        crate::EffectRenderOp::ShiftChannels { .. } => "shift_channels",
        crate::EffectRenderOp::DirectionalBlur { .. } => "directional_blur",
        crate::EffectRenderOp::ChannelMixer { .. } => "channel_mixer",
        crate::EffectRenderOp::FindEdges { .. } => "find_edges",
        crate::EffectRenderOp::Threshold { .. } => "threshold",
        crate::EffectRenderOp::Mosaic { .. } => "mosaic",
        crate::EffectRenderOp::Posterize { .. } => "posterize",
        crate::EffectRenderOp::Tint { .. } => "tint",
        crate::EffectRenderOp::Vibrance { .. } => "vibrance",
        crate::EffectRenderOp::Tritone { .. } => "tritone",
        crate::EffectRenderOp::RadialBlur { .. } => "radial_blur",
        crate::EffectRenderOp::Mirror { .. } => "mirror",
        crate::EffectRenderOp::PolarCoordinates { .. } => "polar_coordinates",
        crate::EffectRenderOp::Flip { .. } => "flip",
        crate::EffectRenderOp::Ripple { .. } => "ripple",
        crate::EffectRenderOp::WaveWarp { .. } => "wave_warp",
        crate::EffectRenderOp::Transform { .. } => "transform",
        crate::EffectRenderOp::StabilizationWarp { .. } => "stabilization_warp",
        crate::EffectRenderOp::CornerPin { .. } => "corner_pin",
        crate::EffectRenderOp::TurbulentDisplace { .. } => "turbulent_displace",
        crate::EffectRenderOp::Deband { .. } => "deband",
        crate::EffectRenderOp::Glow { .. } => "glow",
        crate::EffectRenderOp::FractalNoise { .. } => "fractal_noise",
        crate::EffectRenderOp::Keylight { .. } => "keylight",
        crate::EffectRenderOp::MatteRefine { .. } => "matte_refine",
        crate::EffectRenderOp::Ramp { .. } => "ramp",
        crate::EffectRenderOp::Arithmetic { .. } => "arithmetic",
        crate::EffectRenderOp::LeaveColor { .. } => "leave_color",
        crate::EffectRenderOp::ChangeToColor { .. } => "change_to_color",
        crate::EffectRenderOp::BroadcastSafe { .. } => "broadcast_safe",
        crate::EffectRenderOp::HdrToneMapping { .. } => "hdr_tone_mapping",
        crate::EffectRenderOp::TestSignals { .. } => "test_signals",
        crate::EffectRenderOp::FourColorGradient { .. } => "four_color_gradient",
        crate::EffectRenderOp::Checkerboard { .. } => "checkerboard",
        crate::EffectRenderOp::CellPattern { .. } => "cell_pattern",
        crate::EffectRenderOp::Fractal { .. } => "fractal",
        crate::EffectRenderOp::RemoveColorMatting { .. } => "remove_color_matting",
        crate::EffectRenderOp::PhotoFilter { .. } => "photo_filter",
        crate::EffectRenderOp::Equalize { .. } => "equalize",
        crate::EffectRenderOp::AutoCorrect { .. } => "auto_correct",
        crate::EffectRenderOp::AutoCorrectTemporal { .. } => "auto_correct_temporal",
        crate::EffectRenderOp::PaintBucket { .. } => "paint_bucket",
        crate::EffectRenderOp::PixelPolly { .. } => "pixel_polly",
        crate::EffectRenderOp::BallAction { .. } => "ball_action",
        crate::EffectRenderOp::Plasma { .. } => "plasma",
        crate::EffectRenderOp::Vegas { .. } => "vegas",
        crate::EffectRenderOp::JpegDamage { .. } => "jpeg_damage",
        crate::EffectRenderOp::Colorama { .. } => "colorama",
        crate::EffectRenderOp::ChannelCombiner { .. } => "channel_combiner",
        crate::EffectRenderOp::Grid { .. } => "grid",
        crate::EffectRenderOp::CircleEllipse { .. } => "circle_ellipse",
        crate::EffectRenderOp::CircleEllipseV2 { .. } => "circle_ellipse_v2",
        crate::EffectRenderOp::Fill { .. } => "fill",
        crate::EffectRenderOp::ColorBalance { .. } => "color_balance",
        crate::EffectRenderOp::Choker { .. } => "choker",
        crate::EffectRenderOp::Minimax { .. } => "minimax",
        crate::EffectRenderOp::SpillSuppressor { .. } => "spill_suppressor",
        crate::EffectRenderOp::ChannelBlur { .. } => "channel_blur",
        crate::EffectRenderOp::Median { .. } => "median",
        crate::EffectRenderOp::DustScratches { .. } => "dust_scratches",
        crate::EffectRenderOp::KeyCleaner { .. } => "key_cleaner",
        crate::EffectRenderOp::SmartBlur { .. } => "smart_blur",
        crate::EffectRenderOp::BilateralBlur { .. } => "bilateral_blur",
        crate::EffectRenderOp::ChromaticAberrationRemoval { .. } => "chromatic_aberration_removal",
        crate::EffectRenderOp::Basic3D { .. } => "basic_3d",
        crate::EffectRenderOp::CameraView { .. } => "camera_view",
        crate::EffectRenderOp::BlankingFill { .. } => "blanking_fill",
        crate::EffectRenderOp::Deinterlace { .. } => "deinterlace",
        crate::EffectRenderOp::Watercolor { .. } => "watercolor",
        crate::EffectRenderOp::Scanlines { .. } => "scanlines",
        crate::EffectRenderOp::Abstraction { .. } => "abstraction",
        crate::EffectRenderOp::Cartoon { .. } => "cartoon",
        crate::EffectRenderOp::LightLeak { .. } => "light_leak",
        crate::EffectRenderOp::ColorDifferenceKey { .. } => "color_difference_key",
        crate::EffectRenderOp::CineonConverter { .. } => "cineon_converter",
        crate::EffectRenderOp::ChromaticAdaptation { .. } => "chromatic_adaptation",
        crate::EffectRenderOp::StarBurst { .. } => "star_burst",
        crate::EffectRenderOp::ColorSpaceTransform { .. } => "color_space_transform",
        crate::EffectRenderOp::OcioColorSpaceTransform { .. } => "ocio_color_space_transform",
        crate::EffectRenderOp::AcesTransform { .. } => "aces_transform",
        crate::EffectRenderOp::LightSweep { .. } => "light_sweep",
        crate::EffectRenderOp::Shape { .. } => "shape",
        crate::EffectRenderOp::SolidComposite { .. } => "solid_composite",
        crate::EffectRenderOp::Beam { .. } => "beam",
        crate::EffectRenderOp::Strobe { .. } => "strobe",
        crate::EffectRenderOp::Highlight { .. } => "highlight",
        crate::EffectRenderOp::RadialShadow { .. } => "radial_shadow",
        crate::EffectRenderOp::FilmLook { .. } => "film_look",
        crate::EffectRenderOp::ZoomBlur { .. } => "zoom_blur",
        crate::EffectRenderOp::PageTurn { .. } => "page_turn",
        crate::EffectRenderOp::SetMatte { .. } => "set_matte",
        crate::EffectRenderOp::DisplacementMap { .. } => "displacement_map",
        crate::EffectRenderOp::GrowBounds { .. } => "grow_bounds",
        crate::EffectRenderOp::Smear { .. } => "smear",
        crate::EffectRenderOp::Reshape { .. } => "reshape",
        crate::EffectRenderOp::DetailPreservingUpscale { .. } => "detail_preserving_upscale",
        crate::EffectRenderOp::Glass { .. } => "glass",
        crate::EffectRenderOp::VectorBlur { .. } => "vector_blur",
        crate::EffectRenderOp::LightRays { .. } => "light_rays",
        crate::EffectRenderOp::CameraLensBlur { .. } => "camera_lens_blur",
        crate::EffectRenderOp::DepthBlur { .. } => "depth_blur",
        crate::EffectRenderOp::AdvancedLightning { .. } => "advanced_lightning",
        crate::EffectRenderOp::Paint { .. } => "paint",
        crate::EffectRenderOp::Liquify { .. } => "liquify",
        crate::EffectRenderOp::DeadPixelFixer { .. } => "dead_pixel_fixer",
        crate::EffectRenderOp::FilmDamage { .. } => "film_damage",
        crate::EffectRenderOp::SurfaceMap { .. } => "surface_map",
        crate::EffectRenderOp::LightingEffects { .. } => "lighting_effects",
        crate::EffectRenderOp::VideoCollage { .. } => "video_collage",
        crate::EffectRenderOp::Caustics { .. } => "caustics",
        crate::EffectRenderOp::CardDance { .. } => "card_dance",
        crate::EffectRenderOp::LensDistortion { .. } => "lens_distortion",
        crate::EffectRenderOp::LensFlare { .. } => "lens_flare",
        crate::EffectRenderOp::Bulge { .. } => "bulge",
        crate::EffectRenderOp::Split { .. } => "split",
        crate::EffectRenderOp::LinearColorKey { .. } => "linear_color_key",
        crate::EffectRenderOp::ColorOffset { .. } => "color_offset",
        crate::EffectRenderOp::Extract { .. } => "extract",
        crate::EffectRenderOp::BrightnessContrast { .. } => "brightness_contrast",
        crate::EffectRenderOp::Levels { .. } => "levels",
        crate::EffectRenderOp::Convolution { .. } => "convolution",
        crate::EffectRenderOp::Offset { .. } => "offset",
        crate::EffectRenderOp::Twirl { .. } => "twirl",
        crate::EffectRenderOp::Spherize { .. } => "spherize",
        crate::EffectRenderOp::Magnify { .. } => "magnify",
        crate::EffectRenderOp::Dent { .. } => "dent",
        crate::EffectRenderOp::Warp { .. } => "warp",
        crate::EffectRenderOp::GridWarp { .. } => "grid_warp",
        crate::EffectRenderOp::BezierWarp { .. } => "bezier_warp",
        crate::EffectRenderOp::VrRotateSphere { .. } => "vr_rotate_sphere",
        crate::EffectRenderOp::VrSphereToPlane { .. } => "vr_sphere_to_plane",
        crate::EffectRenderOp::VrProject2D { .. } => "vr_project_2d",
        crate::EffectRenderOp::WireRemoval { .. } => "wire_removal",
        crate::EffectRenderOp::RoughenEdges { .. } => "roughen_edges",
        crate::EffectRenderOp::EyedropperFill { .. } => "eyedropper_fill",
        crate::EffectRenderOp::Noise { .. } => "noise",
        crate::EffectRenderOp::MotionTile { .. } => "motion_tile",
        crate::EffectRenderOp::Kaleidoscope { .. } => "kaleidoscope",
        crate::EffectRenderOp::Bevel { .. } => "bevel",
        crate::EffectRenderOp::Scatter { .. } => "scatter",
        crate::EffectRenderOp::BrushStrokes { .. } => "brush_strokes",
        crate::EffectRenderOp::ColorEmboss { .. } => "color_emboss",
        crate::EffectRenderOp::Emboss { .. } => "emboss",
        crate::EffectRenderOp::DropShadow { .. } => "drop_shadow",
        crate::EffectRenderOp::UnsharpMask { .. } => "unsharp_mask",
        crate::EffectRenderOp::Crop { .. } => "crop",
        crate::EffectRenderOp::CropControlled { .. } => "crop_controlled",
        crate::EffectRenderOp::SelectiveColor { .. } => "selective_color",
        crate::EffectRenderOp::ParticleSystem { .. } => "particle_system",
        crate::EffectRenderOp::MaskPathStroke { .. } => "mask_path_stroke",
        crate::EffectRenderOp::Stroke { .. } => "stroke",
        crate::EffectRenderOp::TemporalFrameBlend { .. } => "temporal_frame_blend",
        crate::EffectRenderOp::TemporalFrameResample { .. } => "temporal_frame_resample",
        crate::EffectRenderOp::TemporalGrain { .. } => "temporal_grain",
        crate::EffectRenderOp::Deflicker { .. } => "deflicker",
        crate::EffectRenderOp::SimpleWireRemoval { .. } => "simple_wire_removal",
        crate::EffectRenderOp::SpatialGrain { .. } => "spatial_grain",
        crate::EffectRenderOp::Lut3D { .. } => "lut3d",
        crate::EffectRenderOp::ColorProfileConverter { .. } => "color_profile_converter",
        crate::EffectRenderOp::DifferenceMatte { .. } => "difference_matte",
        crate::EffectRenderOp::Blend { .. } => "blend",
        crate::EffectRenderOp::CompoundArithmetic { .. } => "compound_arithmetic",
        crate::EffectRenderOp::Calculations { .. } => "calculations",
        crate::EffectRenderOp::SetChannels { .. } => "set_channels",
        crate::EffectRenderOp::AnaglyphStereo { .. } => "anaglyph_stereo",
        crate::EffectRenderOp::CleanPlate { .. } => "clean_plate",
        crate::EffectRenderOp::CompoundBlur { .. } => "compound_blur",
        crate::EffectRenderOp::Texturize { .. } => "texturize",
        crate::EffectRenderOp::PictureInPicture { .. } => "picture_in_picture",
        crate::EffectRenderOp::InnerOuterKey { .. } => "inner_outer_key",
        crate::EffectRenderOp::Custom { .. } => "custom",
    }
}

fn frame_seed_for_output(time: TimelineTime) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-frame-seed-fallback.v1");
    hash_time(&mut hasher, time);
    let digest = hasher.finalize();
    i64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temporal_execution::program::TemporalReads;
    use crate::{
        apply_compiled_effect_graph_rgba_f32, prepare_effect_graph_topology, EffectDeterminism,
        EffectExecutionContract, EffectExecutionEnvelope, EffectExecutionModes,
        EffectExecutionSessionConfig, EffectGraphBuilderState, EffectGraphNode,
        EffectGraphTopology, EffectRenderGraph, EffectResourceLifetime, EffectRoiPropagation,
        EffectTemporalInputExtent,
    };
    use mondrian_core::BlendMode;

    #[test]
    fn multi_source_caustics_temporal_peak_includes_bound_raster_and_transient_storage() {
        let effect = crate::MultiSourceEffect::Caustics(Arc::new(
            crate::CausticsGrade::new(crate::caustics::CausticsParameters::default()).unwrap(),
        ));
        assert_multi_source_peak(&effect, false, 0);
        assert_multi_source_peak(&effect, true, 32 * 16 * 8);
    }

    #[test]
    fn multi_source_card_dance_temporal_peak_charges_the_card_index() {
        let parameters = crate::card_dance::CardDanceParameters {
            rows: 3,
            columns: 5,
            square_cards: false,
            ..Default::default()
        };
        let effect = crate::MultiSourceEffect::CardDance(Arc::new(
            crate::CardDanceGrade::new(parameters).unwrap(),
        ));
        assert_multi_source_peak(&effect, true, 3 * 5 * 96 + (8 + 2 + 1) * 4);
    }

    fn assert_multi_source_peak(effect: &crate::MultiSourceEffect, bound: bool, scratch: usize) {
        let extent = EffectFrameExtent::new(32, 16);
        let frame = 32 * 16 * 16;
        let map = if bound { 17 * 7 * 16 } else { 0 };
        let sources = [None, bound.then_some(EffectGraphNodeId(1)), None];
        let peak = 2 * frame + map + scratch;
        for budget in [peak - 1, peak] {
            let mut working = ScalarWorkingSet::new(budget, frame);
            working.reserve_frame().unwrap();
            working.reserve_bytes(map).unwrap();
            let admission = working.reserve_multi_source(effect, extent, &sources);
            if budget == peak {
                admission.unwrap();
                assert_eq!(working.peak, peak);
                assert_eq!(working.resident_bytes, 2 * frame + map);
            } else {
                assert!(
                    matches!(admission,Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded{required_bytes,..}) if required_bytes==peak)
                );
            }
        }
    }

    #[test]
    fn scene_lighting_temporal_caustics_requires_geometry_only_for_a_directional_sample() {
        use crate::caustics::{CausticsParameters, Light};
        use mondrian_core::{SceneLightFalloff, SceneLightSample, SceneLightSource};
        let mut graph = EffectGraphBuilderState::new();
        let grade = crate::CausticsGrade::new(CausticsParameters {
            light_type: Light::FirstSequence,
            ..Default::default()
        })
        .unwrap();
        graph.append_multi_source(
            crate::MultiSourceEffect::Caustics(Arc::new(grade)),
            [None; 3],
        );
        let graph = crate::compile_reference_render_graph(graph.finish()).unwrap();
        let extent = EffectFrameExtent::new(4, 4);
        let request = EffectTemporalExecutionRequest::new(
            12,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let prepare = |samples: &[SceneLightSample]| {
            let scene = Arc::new(crate::SceneLighting::freeze(samples).unwrap());
            let frozen = graph.bind_scene_lighting(Some(&scene), None);
            prepare_temporal_program_inner(frozen, &request, None)
        };
        let ambient = SceneLightSample::default();
        let point = SceneLightSample {
            source: SceneLightSource::Point {
                position: [1., 2., 3.],
                falloff: SceneLightFalloff::None,
            },
            ..ambient
        };
        prepare(&[]).unwrap();
        prepare(&[ambient, point]).unwrap();
        assert!(matches!(
            prepare(&[point, ambient]),
            Err(EffectTemporalExecutionError::Caustics(
                crate::CausticsError::MissingProjection
            ))
        ));
    }

    #[test]
    fn temporal_straight_copy_preserves_roi_bits_and_first_conversion_error() {
        use mondrian_core::ColorFrameAlpha::{Opaque, StraightFloat};
        let extent = EffectFrameExtent::new(4101, 1);
        let roi = EffectPixelRoi::new(1, 0, extent.width() - 2, 1);
        let request = EffectTemporalFrameRequest {
            generation: 1,
            time: TimelineTime::ZERO,
            frame_extent: extent,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            input_roi: EffectInputRoi::Exact(roi),
            exact_halo: None,
            precision: EffectWorkingPrecision::Float32,
        };
        for (alpha, valid, invalid) in [(Opaque, 1.0, 0.5), (StraightFloat, 0.25, -0.25)] {
            let mut frame = mondrian_core::color::WorkingRgbaF32Frame {
                width: extent.width(),
                height: extent.height(),
                sampling: request.sampling(),
                alpha,
                color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                data: vec![[-0.0, -4.0, 16.0, valid]; extent.width() as usize],
            };
            frame.data[0][0] = f32::NAN; // Outside the requested coverage.
            let stage = |frame: &mondrian_core::color::WorkingRgbaF32Frame| {
                EffectFrameTileF32::from_working_frame(frame, request, 0, &mut || Ok(()))
            };
            let tile = stage(&frame).unwrap();
            assert_eq!(tile.roi(), roi);
            assert_eq!(tile.pixels().len(), roi.width() as usize);
            for (actual, expected) in tile.pixels().iter().zip(&frame.data[1..]) {
                assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
            }
            let tail = roi.width() as usize;
            frame.data[tail - 1][3] = invalid;
            frame.data[tail][0] = f32::INFINITY;
            let first = crate::convert_alpha_sample(
                frame.data[tail - 1],
                alpha,
                temporal_coverage_format().alpha(),
            )
            .unwrap_err();
            assert_eq!(
                stage(&frame).unwrap_err(),
                EffectTemporalFrameProviderError::from(first)
            );
        }
    }

    #[test]
    fn source_tile_validation_stops_before_reading_later_pixels() {
        let extent = EffectFrameExtent::new(512, 256);
        let count = extent.width() as usize * extent.height() as usize;
        let mut pixels = vec![[1.0; 4]; count];
        pixels.last_mut().unwrap()[0] = f32::NAN;
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let roi = extent.full_frame_roi();
        let mut visited_batches = 0;
        let result = EffectFrameTileF32::new_controlled(
            TimelineTime::ZERO,
            extent,
            sampling,
            roi,
            0,
            pixels.clone(),
            &mut || {
                visited_batches += 1;
                if visited_batches == 2 {
                    return Err(EffectTemporalFrameProviderError::Canceled);
                }
                Ok(())
            },
        );
        assert!(matches!(
            result,
            Err(EffectTemporalFrameProviderError::Canceled)
        ));
        assert_eq!(visited_batches, 2);
        let result = EffectFrameTileF32::new(TimelineTime::ZERO, extent, sampling, roi, 0, pixels);
        assert!(matches!(
            result,
            Err(EffectTemporalFrameProviderError::InvalidTile { .. })
        ));
    }

    #[test]
    fn output_tile_transfer_never_clones_shared_pixels() {
        let extent = EffectFrameExtent::new(2, 1);
        let pixels = vec![[1.0; 4]; 2];
        let pointer = pixels.as_ptr();
        let tile = EffectFrameTileF32::new(
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            0,
            pixels,
        )
        .unwrap();
        let shared = tile.clone();
        let tile = tile.try_into_pixels().expect_err("shared backing must not be silently copied");
        assert_eq!(tile.pixels().as_ptr(), pointer);
        drop(shared);
        let pixels = tile.try_into_pixels().unwrap();
        assert_eq!(pixels.as_ptr(), pointer);
    }

    #[test]
    fn temporal_blend_checks_cancellation_at_fixed_pixel_chunks() {
        let current = vec![[1.0, 0.0, 0.0, 1.0]; 8_193];
        let past = vec![[0.0, 0.0, 1.0, 1.0]; 8_193];
        let mut checkpoints = 0_u32;
        let result = mix_temporal_frames_controlled(&current, &past, 0.5, &mut || {
            checkpoints = checkpoints.saturating_add(1);
            if checkpoints == 2 {
                Err(EffectTemporalExecutionError::Canceled)
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err(EffectTemporalExecutionError::Canceled));
        assert_eq!(
            checkpoints, 2,
            "8,193 pixels must cross a 4,096-pixel checkpoint boundary"
        );
    }

    struct GradientProvider {
        identity: EffectTemporalSourceIdentity,
        extent: EffectFrameExtent,
        requests: Vec<EffectTemporalFrameRequest>,
        last_destination: Option<*const [f32; 4]>,
    }

    impl GradientProvider {
        fn new(extent: EffectFrameExtent) -> Self {
            Self {
                identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([7; 32]),
                extent,
                requests: Vec::new(),
                last_destination: None,
            }
        }

        fn pixel(time: TimelineTime, x: u32, y: u32) -> [f32; 4] {
            [
                time.to_f64() as f32 + x as f32 * 0.1,
                y as f32 * 0.2,
                (x + y) as f32 * 0.05,
                1.0,
            ]
        }
    }

    impl EffectTemporalFrameProvider for GradientProvider {
        fn source_identity(
            &self,
        ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError> {
            Ok(self.identity)
        }

        fn retained_coverage_bytes(&self) -> usize {
            0
        }

        fn copy_frame(
            &mut self,
            request: EffectTemporalFrameRequest,
            cancellation: &ExecutionCancellationToken,
            destination: &mut Vec<[f32; 4]>,
        ) -> Result<(), EffectTemporalFrameProviderError> {
            if cancellation.is_canceled() {
                return Err(EffectTemporalFrameProviderError::Canceled);
            }
            assert_eq!(request.frame_extent(), self.extent);
            assert!(destination.is_empty());
            let roi = request.input_roi().region();
            for y in roi.y()..roi.y() + roi.height() {
                for x in roi.x()..roi.x() + roi.width() {
                    destination.push(Self::pixel(request.time(), x, y));
                }
                provider_cancellation_checkpoint(cancellation)?;
            }
            self.requests.push(request);
            self.last_destination = Some(destination.as_ptr());
            Ok(())
        }
    }

    fn bind_linear(
        ops: impl IntoIterator<Item = crate::EffectRenderOp>,
        contract: EffectExecutionContract,
    ) -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        for op in ops {
            builder.append_unary(op);
        }
        let graph = builder.finish();
        bind_graph(graph, contract)
    }

    fn bind_graph(
        graph: EffectRenderGraph,
        contract: EffectExecutionContract,
    ) -> Arc<CompiledEffectGraph> {
        let topology = prepare_effect_graph_topology(&graph).expect("valid topology");
        let source = EffectGraphNodeId(0);
        let output = graph.output.expect("graph output");
        let emitted_nodes = graph
            .nodes
            .iter()
            .filter_map(|node| (node.id != source).then_some(node.id))
            .collect::<Vec<_>>();
        topology
            .bind_with_execution_bindings(
                graph,
                EffectExecutionEnvelope::new(contract, Arc::from([contract])),
                Arc::from([crate::graph::CompiledEffectStageBinding::new(
                    0,
                    contract,
                    source,
                    output,
                    emitted_nodes,
                )]),
            )
            .expect("bound graph")
    }

    fn bind_effected_temporal_graph(
        exposure: f32,
        offset: TimelineTime,
    ) -> Arc<CompiledEffectGraph> {
        let current = EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        };
        let temporal = temporal_contract(offset, EffectRoiPropagation::PixelLocal);
        let aggregate = current.compose(temporal).expect("composed contracts");
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: crate::EffectRenderOp::ColorAdjust {
                            exposure,
                            contrast: 1.0,
                            saturation: 1.0,
                            working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                        },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(1),
                        op: crate::EffectRenderOp::TemporalFrameBlend {
                            sample_offset: past_offset(offset),
                            mix: 0.5,
                        },
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };
        prepare_effect_graph_topology(&graph)
            .expect("valid topology")
            .bind_with_execution_bindings(
                graph,
                EffectExecutionEnvelope::new(aggregate, Arc::from([current, temporal])),
                Arc::from([
                    crate::graph::CompiledEffectStageBinding::new(
                        0,
                        current,
                        EffectGraphNodeId(0),
                        EffectGraphNodeId(1),
                        Arc::from([EffectGraphNodeId(1)]),
                    ),
                    crate::graph::CompiledEffectStageBinding::new(
                        1,
                        temporal,
                        EffectGraphNodeId(1),
                        EffectGraphNodeId(2),
                        Arc::from([EffectGraphNodeId(2)]),
                    ),
                ]),
            )
            .expect("bound effected temporal graph")
    }

    fn temporal_contract(
        past: TimelineTime,
        roi_propagation: EffectRoiPropagation,
    ) -> EffectExecutionContract {
        EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(past),
                future: EffectTemporalSpan::None,
            },
            roi_propagation,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        }
    }

    fn past_offset(duration: TimelineTime) -> TimelineTime {
        TimelineTime::ZERO.checked_sub(duration).expect("past offset")
    }

    fn dag_contract(past: EffectTemporalSpan) -> EffectExecutionContract {
        dag_contract_with_extent(EffectTemporalInputExtent {
            past,
            future: EffectTemporalSpan::None,
        })
    }

    fn dag_contract_with_extent(
        temporal_input: EffectTemporalInputExtent,
    ) -> EffectExecutionContract {
        EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::GeneralDag,
        }
    }

    #[test]
    fn echo_binds_raster_extent_and_pixels_by_temporal_auxiliary_context() {
        use crate::EffectType;
        use mondrian_core::{AssetId, PropertyValue, VisualSourceReference, WorkingColorSpace};
        let mut matte = crate::instantiate_effect_node(EffectType::SetMatte).unwrap();
        matte
            .set_static_value_by_parameter(
                &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: Default::default(),
                }),
            )
            .unwrap();
        let mut echo = crate::instantiate_effect_node(EffectType::Echo).unwrap();
        for (key, value) in [
            ("echo_time", PropertyValue::Float(-0.25)),
            ("operator", PropertyValue::Enum("normal".to_owned())),
            ("starting_intensity", PropertyValue::Float(0.5)),
        ] {
            echo.set_static_value_by_parameter(&EffectType::Echo.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let program =
            PreparedEffectProgram::prepare(&[matte, echo], &[], WorkingColorSpace::LinearRec709)
                .unwrap();
        let extent = EffectFrameExtent::new(3, 2);
        let now = TimelineTime::new(1, 2).unwrap();
        let historical = TimelineTime::new(1, 4).unwrap();
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            now,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let execution = prepare_temporal_frame_execution(&program, &request, |_| Ok(1)).unwrap();
        let demands = execution.auxiliary_demands();
        assert_eq!(
            demands
                .demands()
                .iter()
                .map(|demand| (demand.context_time(), demand.slot()))
                .collect::<Vec<_>>(),
            [(now, 0), (historical, 0)]
        );
        let freeze = |history_alpha, skip_history| {
            PreparedTemporalAuxiliarySet::prepare(
                EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([4; 32]),
                demands.generation(),
                demands.demands().iter().filter_map(|&demand| {
                    let current = demand.context_time() == now;
                    if !current && skip_history {
                        return None;
                    }
                    let (extent, alpha) = if current {
                        (EffectFrameExtent::new(1, 3), 0.0)
                    } else {
                        (EffectFrameExtent::new(5, 2), history_alpha)
                    };
                    let domain = mondrian_core::ImageSampling::UNIT_SQUARE;
                    let request = demand.request(demands.generation(), extent, domain);
                    let pixels = vec![[1.0, 1.0, 1.0, alpha]; checked_pixel_count(extent).unwrap()];
                    Some((
                        request,
                        crate::EffectFloatFrame::from_pixels(
                            extent,
                            request.format(),
                            domain,
                            pixels,
                        )
                        .unwrap(),
                    ))
                }),
            )
            .unwrap()
        };
        let mut session = EffectExecutionSession::default();
        let mut run = |history_alpha, skip_history| {
            session.execute_prepared_temporal_f32_with_auxiliary(
                &execution,
                &mut GradientProvider::new(extent),
                &mut freeze(history_alpha, skip_history),
                &mut crate::EffectProcessorControl::uncancelled(),
            )
        };
        let mixed = run(1.0, false).unwrap();
        assert!(mixed.tile().pixels().iter().all(|pixel| (pixel[3] - 0.5).abs() < 1e-6));
        let disabled = run(0.0, false).unwrap();
        assert_ne!(mixed.cache_identity(), disabled.cache_identity());
        assert!(disabled.tile().pixels().iter().all(|pixel| pixel[3] == 0.0));
        assert!(
            matches!(run(1.0, true), Err(EffectTemporalExecutionError::AuxiliaryFrameMissing { time, slot: 0 }) if time == historical)
        );
    }

    #[test]
    fn temporal_grain_freezes_two_signed_roi_reads_and_rejects_motion() {
        use crate::grain_temporal::GrainTemporalGrade;
        let previous = TimelineTime::new(-1, 8).unwrap();
        let following = TimelineTime::new(1, 4).unwrap();
        let offsets = [Some(previous), Some(following)];
        let extent = EffectFrameExtent::new(4, 2);
        let request = EffectTemporalExecutionRequest::new(
            9,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectPixelRoi::new(1, 0, 2, 1),
            ExecutionCancellationToken::new(),
        );
        let run = |sigma: [f32; 3]| {
            let grade = GrainTemporalGrade::new(offsets, sigma, 1.0, 1.0).unwrap();
            let graph = bind_linear(
                [crate::EffectRenderOp::TemporalGrain { grade }],
                EffectExecutionContract {
                    temporal_input: grade.temporal_extent(),
                    ..temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal)
                },
            );
            let mut provider = GradientProvider::new(extent);
            let output = EffectExecutionSession::default()
                .execute_temporal_roi_f32(&graph, &request, &mut provider)
                .unwrap();
            assert_eq!(
                provider.requests.iter().map(|sample| sample.time()).collect::<Vec<_>>(),
                [TimelineTime::ZERO, previous, following],
            );
            assert!(provider
                .requests
                .iter()
                .all(|sample| sample.input_roi().region() == request.output_roi()));
            output
        };
        let stationary = run([0.2; 3]);
        let moving = run([0.001; 3]);
        assert!((stationary.tile().pixels()[0][0] - (0.1 + 0.125 / 3.0)).abs() < 1.0e-6);
        assert_eq!(stationary.tile().pixels()[0][3], 1.0);
        assert_eq!(
            moving.tile().pixels()[0],
            GradientProvider::pixel(TimelineTime::ZERO, 1, 0)
        );
        assert_ne!(stationary.cache_identity(), moving.cache_identity());
    }

    #[test]
    fn source_grain_calibration_freezes_one_profile_and_only_admitted_taps() {
        use crate::{
            grain_calibration::{GrainCalibrationRequest, GrainCalibrationSettings},
            grain_spatial::{GrainSpatialGrade, GrainSpatialShaping},
            grain_temporal::GrainTemporalGrade,
            EffectRenderOp,
        };
        let calibration =
            GrainCalibrationRequest::new(4, GrainCalibrationSettings::DEFAULT).unwrap();
        let offset = TimelineTime::new(1, 24).unwrap();
        let temporal = GrainTemporalGrade::awaiting_source_calibration(
            [Some(past_offset(offset)), Some(offset)],
            calibration,
            0.8,
            0.9,
        )
        .unwrap();
        let spatial = GrainSpatialGrade::awaiting_source_calibration(
            calibration,
            [2.0; 3],
            GrainSpatialShaping::default(),
        )
        .unwrap();
        let graph = bind_linear(
            [
                EffectRenderOp::TemporalGrain { grade: temporal },
                EffectRenderOp::SpatialGrain { grade: spatial },
            ],
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                temporal_input: temporal.temporal_extent(),
                ..temporal_contract(
                    offset,
                    EffectRoiPropagation::Expand { horizontal_pixels: 1, vertical_pixels: 1 },
                )
            },
        );
        let extent = EffectFrameExtent::new(4, 4);
        let request = EffectTemporalExecutionRequest::new(
            12,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        assert!(matches!(
            prepare_temporal_program_inner(Arc::clone(&graph), &request, None),
            Err(EffectTemporalExecutionError::InvalidTemporalOperation { .. })
        ));
        let mut resolved = 0;
        let sigma = [0.08, 0.09, 0.1];
        let bound = graph
            .bind_grain_calibration(
                |key| {
                    assert_eq!(key, calibration);
                    resolved += 1;
                    Ok(Some(sigma))
                },
                |tap| Ok(tap == offset),
            )
            .unwrap();
        assert_eq!(resolved, 1);
        assert_ne!(bound.semantic_fingerprint(), graph.semantic_fingerprint());
        assert_eq!(bound.grain_calibration_requests().count(), 0);
        let execution = prepare_temporal_execution_inner(bound, &request, None).unwrap();
        assert_eq!(
            execution
                .demands()
                .requests()
                .iter()
                .map(|sample| sample.time())
                .collect::<Vec<_>>(),
            [TimelineTime::ZERO, offset],
        );
        let schedule = execution.plan_gpu_execution().unwrap();
        assert!(schedule.steps().iter().any(|step| matches!(
            step.operation(), TemporalGpuStepOperation::TemporalGrain { grade, .. }
                if grade.gpu_controls()[0][..3] == sigma
        )));
        assert!(schedule.steps().iter().any(|step| matches!(
            step.operation(), TemporalGpuStepOperation::Spatial { plan, .. }
                if matches!(plan.stages(), [crate::EffectGpuStage::Spatial {
                    pass: crate::EffectGpuSpatialPass::SpatialGrain { grade }, ..
                }] if grade.gpu_controls()[0][..3] == sigma)
        )));
        let missing = graph
            .bind_grain_calibration(
                |_| Ok(None),
                |_| panic!("a missing profile cannot ask for neighbors"),
            )
            .unwrap();
        let pending = prepare_temporal_program_inner(missing, &request, None).unwrap();
        assert_eq!(pending.source_times(), [TimelineTime::ZERO]);
    }

    #[test]
    fn spatial_grain_after_temporal_grain_uses_the_exact_raster_halo() {
        use crate::{grain_spatial::GrainSpatialGrade, grain_temporal::GrainTemporalGrade};

        let radius = TimelineTime::new(1, 8).unwrap();
        let temporal = GrainTemporalGrade::new(
            [Some(past_offset(radius)), Some(radius)],
            [0.15; 3],
            0.8,
            0.9,
        )
        .unwrap();
        let spatial = GrainSpatialGrade::new(
            [0.12; 3],
            [2.0; 3],
            crate::grain_spatial::GrainSpatialShaping { size_bias: 0.4, ..Default::default() },
        )
        .unwrap();
        let contract = EffectExecutionContract {
            temporal_input: temporal.temporal_extent(),
            ..temporal_contract(
                radius,
                EffectRoiPropagation::Expand { horizontal_pixels: 2, vertical_pixels: 2 },
            )
        };
        let graph = bind_linear(
            [
                crate::EffectRenderOp::TemporalGrain { grade: temporal },
                crate::EffectRenderOp::SpatialGrain { grade: spatial },
            ],
            contract,
        );
        let extent = EffectFrameExtent::new(11, 10);
        let run = |roi| {
            let request = EffectTemporalExecutionRequest::new(
                11,
                EffectExecutionContinuity::Discontinuous,
                TimelineTime::ZERO,
                extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                roi,
                ExecutionCancellationToken::new(),
            );
            let mut provider = GradientProvider::new(extent);
            let frame = EffectExecutionSession::default()
                .execute_temporal_roi_f32(&graph, &request, &mut provider)
                .unwrap();
            (frame, provider.requests)
        };
        let (full, _) = run(extent.full_frame_roi());
        let (tile, demands) = run(EffectPixelRoi::new(3, 3, 2, 2));
        assert_eq!(demands.len(), 3);
        assert!(demands
            .iter()
            .all(|demand| demand.input_roi().region() == EffectPixelRoi::new(1, 1, 6, 6)));
        let full = full.tile().pixels();
        assert_eq!(
            tile.tile().pixels(),
            [full[36], full[37], full[47], full[48]]
        );
    }

    #[test]
    fn finite_past_processor_fetches_exact_signed_owner_domain_times() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: past_offset(offset),
                mix: 0.25,
            }],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(4, 2);
        let mut provider = GradientProvider::new(extent);
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 4,
            max_cache_bytes: 1024 * 1024,
            max_working_bytes: 1024 * 1024,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let request = EffectTemporalExecutionRequest::new(
            9,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::new(1, 4).expect("time"),
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectPixelRoi::new(1, 0, 2, 1),
            ExecutionCancellationToken::new(),
        );
        let output = session
            .execute_temporal_roi_f32(&graph, &request, &mut provider)
            .expect("temporal output");
        assert_eq!(provider.requests.len(), 2);
        assert_eq!(
            provider.requests[0].time(),
            TimelineTime::new(1, 4).expect("time")
        );
        assert_eq!(
            provider.requests[1].time(),
            TimelineTime::new(-1, 4).expect("signed past time")
        );
        let current = GradientProvider::pixel(request.output_time(), 1, 0);
        let past =
            GradientProvider::pixel(TimelineTime::new(-1, 4).expect("signed past time"), 1, 0);
        assert_eq!(
            output.tile().pixels()[0],
            mix_straight_rgba(current, past, 0.25)
        );
    }

    #[test]
    fn finite_future_processor_fetches_exact_signed_owner_domain_times() {
        let offset = TimelineTime::new(1, 3).expect("offset");
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend { sample_offset: offset, mix: 0.25 }],
            EffectExecutionContract {
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::None,
                    future: EffectTemporalSpan::Finite(offset),
                },
                ..temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal)
            },
        );
        let extent = EffectFrameExtent::new(4, 2);
        let mut provider = GradientProvider::new(extent);
        let mut session = EffectExecutionSession::default();
        let request = EffectTemporalExecutionRequest::new(
            10,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::new(1, 4).expect("time"),
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectPixelRoi::new(1, 0, 2, 1),
            ExecutionCancellationToken::new(),
        );
        let demands = collect_temporal_frame_demands(&graph, &request).expect("future demands");
        assert_eq!(
            demands.requests().iter().map(|demand| demand.time()).collect::<Vec<_>>(),
            vec![
                TimelineTime::new(1, 4).expect("time"),
                TimelineTime::new(7, 12).expect("future time"),
            ]
        );

        let output = session
            .execute_temporal_roi_f32(&graph, &request, &mut provider)
            .expect("future temporal output");
        assert_eq!(output.provider_requests(), 2);
        assert_eq!(provider.requests.len(), 2);
        let current = GradientProvider::pixel(request.output_time(), 1, 0);
        let future = GradientProvider::pixel(TimelineTime::new(7, 12).expect("future time"), 1, 0);
        assert_eq!(
            output.tile().pixels()[0],
            mix_straight_rgba(current, future, 0.25)
        );
    }

    #[test]
    fn signed_multi_tap_program_deduplicates_samples_and_matches_tiled_execution() {
        let past = TimelineTime::new(1, 2).expect("past");
        let future = TimelineTime::new(1, 4).expect("future");
        let graph = bind_graph(
            EffectRenderGraph {
                nodes: vec![
                    EffectGraphNode {
                        id: EffectGraphNodeId(0),
                        kind: EffectGraphNodeKind::Source,
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(1),
                        kind: EffectGraphNodeKind::UnaryEffect {
                            input: EffectGraphNodeId(0),
                            op: crate::EffectRenderOp::TemporalFrameBlend {
                                sample_offset: past_offset(past),
                                mix: 0.25,
                            },
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(2),
                        kind: EffectGraphNodeKind::UnaryEffect {
                            input: EffectGraphNodeId(0),
                            op: crate::EffectRenderOp::TemporalFrameBlend {
                                sample_offset: future,
                                mix: 0.5,
                            },
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(3),
                        kind: EffectGraphNodeKind::UnaryEffect {
                            input: EffectGraphNodeId(0),
                            op: crate::EffectRenderOp::TemporalFrameBlend {
                                sample_offset: future,
                                mix: 0.75,
                            },
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(4),
                        kind: EffectGraphNodeKind::MultiInput {
                            inputs: vec![
                                EffectGraphNodeId(1),
                                EffectGraphNodeId(2),
                                EffectGraphNodeId(3),
                            ],
                            blend_mode: BlendMode::Normal,
                            opacity: 0.25,
                        },
                    },
                ],
                output: Some(EffectGraphNodeId(4)),
            },
            dag_contract_with_extent(EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(past),
                future: EffectTemporalSpan::Finite(future),
            }),
        );
        let extent = EffectFrameExtent::new(17, 11);
        let output_time = TimelineTime::new(3, 2).expect("output time");
        let request = EffectTemporalExecutionRequest::new(
            11,
            EffectExecutionContinuity::Continuous,
            output_time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let demands = collect_temporal_frame_demands(&graph, &request).expect("multi-tap demands");
        assert_eq!(
            demands.requests().iter().map(|demand| demand.time()).collect::<Vec<_>>(),
            vec![
                output_time,
                TimelineTime::ONE,
                TimelineTime::new(7, 4).expect("future time"),
            ],
            "the provider contract preserves schedule order and de-duplicates exact times"
        );

        let mut direct_session = EffectExecutionSession::default();
        let mut direct_provider = GradientProvider::new(extent);
        let direct = direct_session
            .execute_temporal_f32(&graph, &request, &mut direct_provider)
            .expect("direct multi-tap output");
        assert_eq!(direct.provider_requests(), 3);
        assert_eq!(direct_provider.requests.len(), 3);

        let current = GradientProvider::pixel(output_time, 0, 0);
        let past_pixel = GradientProvider::pixel(TimelineTime::ONE, 0, 0);
        let future_pixel =
            GradientProvider::pixel(TimelineTime::new(7, 4).expect("future time"), 0, 0);
        let past_value = mix_straight_rgba(current, past_pixel, 0.25);
        let future_half = mix_straight_rgba(current, future_pixel, 0.5);
        let future_three_quarters = mix_straight_rgba(current, future_pixel, 0.75);
        let expected = crate::adjustment::blend_rgba_f32_pixel(
            crate::adjustment::blend_rgba_f32_pixel(
                past_value,
                future_half,
                0.25,
                BlendMode::Normal,
            ),
            future_three_quarters,
            0.25,
            BlendMode::Normal,
        );
        assert_eq!(direct.tile().pixels()[0], expected);

        let output_bytes = std::mem::size_of_val(direct.tile().pixels());
        let budget = output_bytes + 512;
        let mut tiled_session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget));
        let mut tiled_provider = GradientProvider::new(extent);
        let tiled = tiled_session
            .execute_temporal_f32(&graph, &request, &mut tiled_provider)
            .expect("tiled multi-tap output");
        assert!(tiled.execution_tiles() > 1);
        assert!(tiled.peak_working_bytes() <= budget);
        assert_eq!(tiled.tile().pixels(), direct.tile().pixels());
        assert_eq!(tiled.provider_requests(), tiled.execution_tiles() * 3);
    }

    #[test]
    fn typed_image_tile_preserves_float_emission_and_representation_on_ownership_transfer() {
        let time = TimelineTime::new(-3, 2).unwrap();
        let extent = EffectFrameExtent::new(4, 3);
        let roi = EffectPixelRoi::new(1, 1, 2, 1);
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let format = temporal_coverage_format()
            .with_alpha(mondrian_core::ColorFrameAlpha::PremultipliedFloat);
        let pixels = vec![[3.0, -0.25, 2.0, 0.0], [4.0, 1.0, 0.0, 1.5]];
        assert!(
            EffectFrameTileF32::new(time, extent, sampling, roi, 7, pixels.clone()).is_err(),
            "coverage constructor retains its original contract"
        );
        let tile = EffectFrameTileF32::new_with_format(
            time,
            extent,
            sampling,
            roi,
            7,
            format,
            pixels.clone(),
        )
        .unwrap();
        let shared = tile.clone();
        let retained = tile.try_into_float_frame().unwrap_err();
        assert_eq!(retained.format(), format);
        assert_eq!(retained.time(), time);
        assert_eq!(retained.frame_seed(), 7);
        assert_eq!(retained.pixels(), pixels);
        drop(shared);
        let allocation = retained.pixels().as_ptr();
        let frame = retained.try_into_float_frame().unwrap();
        assert_eq!(frame.extent(), EffectFrameExtent::new(2, 1));
        assert_eq!(frame.format(), format);
        assert_eq!(frame.sampling(), sampling);
        assert_eq!(frame.pixels(), pixels);
        assert_eq!(frame.pixels().as_ptr(), allocation);
    }

    #[test]
    fn temporal_frame_set_refuses_typed_images_outside_its_coverage_contract() {
        let offset = TimelineTime::new(1, 2).unwrap();
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: past_offset(offset),
                mix: 0.25,
            }],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(2, 1);
        let request = EffectTemporalExecutionRequest::new(
            19,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let batch = collect_temporal_frame_demands(&graph, &request).unwrap();
        assert!(!batch.requests().is_empty());
        for format in [
            temporal_coverage_format()
                .with_alpha(mondrian_core::ColorFrameAlpha::PremultipliedCoverage),
            temporal_coverage_format().with_alpha(mondrian_core::ColorFrameAlpha::StraightFloat),
            temporal_coverage_format().with_domain(crate::EffectColorDomain::DisplayEncodedRgb {
                color_space: mondrian_core::ColorSpace::Rec709,
            }),
        ] {
            let tiles = batch
                .requests()
                .iter()
                .copied()
                .map(|demand| {
                    let roi = demand.input_roi().region();
                    (
                        demand,
                        EffectFrameTileF32::new_with_format(
                            demand.time(),
                            extent,
                            request.sampling(),
                            roi,
                            0,
                            format,
                            vec![[0.25, 0.5, 0.75, 1.0]; checked_pixel_count(roi).unwrap()],
                        )
                        .unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            let result = PreparedTemporalFrameSet::prepare(
                EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([47; 32]),
                batch.clone(),
                tiles,
            );
            assert!(
                matches!(
                    result,
                    Err(PreparedTemporalFrameSetError::InvalidTile { .. })
                ),
                "representation must not be inferred from otherwise legal coverage pixels"
            );
        }
    }

    #[test]
    fn frozen_batch_collects_once_and_is_the_only_execution_provider() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let graph = bind_linear(
            [
                crate::EffectRenderOp::TemporalFrameBlend {
                    sample_offset: past_offset(offset),
                    mix: 0.25,
                },
                crate::EffectRenderOp::ColorAdjust {
                    exposure: 0.0,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                },
            ],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(4, 2);
        let request = EffectTemporalExecutionRequest::new(
            19,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::new(3, 2).expect("time"),
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(1234);
        let batch = collect_temporal_frame_demands(&graph, &request).expect("collect demands");
        assert_eq!(batch.generation(), 19);
        assert_eq!(
            batch.requests().iter().map(|request| request.time()).collect::<Vec<_>>(),
            vec![TimelineTime::new(3, 2).expect("time"), TimelineTime::ONE]
        );

        let identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([11; 32]);
        let resolved = batch
            .requests()
            .iter()
            .copied()
            .map(|demand| {
                let roi = demand.input_roi().region();
                let pixels = (0..checked_pixel_count(roi).expect("pixel count"))
                    .map(|_| [demand.time().to_f64() as f32, 0.0, 0.0, 1.0])
                    .collect::<Vec<_>>();
                let tile = EffectFrameTileF32::new(
                    demand.time(),
                    demand.frame_extent(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    roi,
                    demand.time().numerator(),
                    pixels,
                )
                .expect("tile");
                (demand, tile)
            })
            .collect::<Vec<_>>();
        let mut frozen =
            PreparedTemporalFrameSet::prepare(identity, batch, resolved).expect("freeze batch");
        let mut session = EffectExecutionSession::default();
        let output = session
            .execute_temporal_roi_f32(&graph, &request, &mut frozen)
            .expect("execute only from frozen frames");
        assert_eq!(output.provider_requests(), 2);
        assert_eq!(frozen.len(), 2);
        assert_eq!(output.tile().frame_seed(), 1234);
        assert_eq!(output.tile().pixels()[0], [1.375, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn demand_collection_rejects_effects_before_temporal_blend() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let graph = bind_linear(
            [
                crate::EffectRenderOp::ColorAdjust {
                    exposure: 0.0,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                },
                crate::EffectRenderOp::TemporalFrameBlend {
                    sample_offset: past_offset(offset),
                    mix: 0.5,
                },
            ],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(2, 2);
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        assert!(matches!(
            collect_temporal_frame_demands(&graph, &request),
            Err(EffectTemporalExecutionError::UnsupportedTemporalShape { .. })
        ));
    }

    #[test]
    fn prepared_temporal_execution_reevaluates_upstream_effects_at_sample_time() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let root = bind_effected_temporal_graph(1.0, offset);
        let sampled = bind_effected_temporal_graph(-1.0, offset);
        let extent = EffectFrameExtent::new(1, 1);
        let request = EffectTemporalExecutionRequest::new(
            77,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(24);
        let mut evaluate_sample = |time| {
            assert_eq!(time, TimelineTime::new(1, 2).expect("sample time"));
            Ok((Arc::clone(&sampled), 12))
        };
        let prepared = prepare_temporal_execution_inner(
            Arc::clone(&root),
            &request,
            Some(&mut evaluate_sample),
        )
        .expect("time-expanded effected execution");
        ensure_temporal_program(&prepared.program).expect("finite temporal program");
        assert_eq!(
            prepared
                .demands()
                .requests()
                .iter()
                .map(|request| request.time())
                .collect::<Vec<_>>(),
            vec![
                TimelineTime::ONE,
                TimelineTime::new(1, 2).expect("sample time")
            ]
        );
        let identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([31; 32]);
        let resolved = prepared
            .demands()
            .requests()
            .iter()
            .copied()
            .map(|demand| {
                let tile = EffectFrameTileF32::new(
                    demand.time(),
                    demand.frame_extent(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    demand.input_roi().region(),
                    0,
                    vec![[demand.time().to_f64() as f32, 0.0, 0.0, 1.0]],
                )
                .expect("resolved source");
                (demand, tile)
            })
            .collect::<Vec<_>>();
        let mut frozen =
            PreparedTemporalFrameSet::prepare(identity, prepared.demands().clone(), resolved)
                .expect("frozen sources");
        let mut session = EffectExecutionSession::default();
        let output = session
            .execute_prepared_temporal_f32(&prepared, &mut frozen)
            .expect("effected temporal output");
        assert_eq!(output.tile().pixels(), &[[1.125, 0.0, 0.0, 1.0]]);
        assert_eq!(output.tile().frame_seed(), 24);
    }

    #[test]
    fn temporal_power_window_dag_matches_full_frame_reference_in_direct_and_tiled_execution() {
        let amount = 0.625;
        let offset = TimelineTime::new(1, 2).expect("offset");
        let mask_shape = crate::mask::MaskShape::Path {
            points: vec![
                crate::mask::BezierPoint::new(glam::Vec2::new(0.12, 0.15)),
                crate::mask::BezierPoint::new(glam::Vec2::new(0.86, 0.2)),
                crate::mask::BezierPoint::new(glam::Vec2::new(0.72, 0.84)),
                crate::mask::BezierPoint::new(glam::Vec2::new(0.18, 0.76)),
            ],
            closed: true,
        };
        let secondary_shape = crate::mask::MaskShape::Ellipse {
            center: glam::Vec2::new(0.58, 0.48),
            radii: glam::Vec2::new(0.24, 0.31),
        };
        let graph = bind_graph(
            EffectRenderGraph {
                nodes: vec![
                    EffectGraphNode {
                        id: EffectGraphNodeId(0),
                        kind: EffectGraphNodeKind::Source,
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(1),
                        kind: EffectGraphNodeKind::UnaryEffect {
                            input: EffectGraphNodeId(0),
                            op: crate::EffectRenderOp::TemporalFrameBlend {
                                sample_offset: past_offset(offset),
                                mix: 0.5,
                            },
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(2),
                        kind: EffectGraphNodeKind::MaskSource {
                            shape: mask_shape.clone(),
                            feather: 2.5,
                            expansion: 1.0,
                            opacity: 0.8,
                            invert: false,
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(3),
                        kind: EffectGraphNodeKind::MaskSource {
                            shape: secondary_shape.clone(),
                            feather: 1.25,
                            expansion: -0.5,
                            opacity: 0.65,
                            invert: true,
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(4),
                        kind: EffectGraphNodeKind::MaskCombine {
                            left: EffectGraphNodeId(2),
                            right: EffectGraphNodeId(3),
                            mask_op: crate::mask::MaskOp::Difference.into(),
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(5),
                        kind: EffectGraphNodeKind::MatteMix {
                            base: EffectGraphNodeId(0),
                            graded: EffectGraphNodeId(1),
                            matte: EffectGraphNodeId(4),
                            amount,
                        },
                    },
                ],
                output: Some(EffectGraphNodeId(5)),
            },
            dag_contract(EffectTemporalSpan::Finite(offset)),
        );
        let extent = EffectFrameExtent::new(8, 4);
        let output_time = TimelineTime::ONE;
        let partial_roi = EffectPixelRoi::new(2, 1, 3, 2);
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            output_time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            partial_roi,
            ExecutionCancellationToken::new(),
        );
        let demands = collect_temporal_frame_demands(&graph, &request).expect("Mask demands");
        assert_eq!(demands.requests()[0].input_roi().region(), partial_roi);

        let past_time = output_time.checked_sub(offset).expect("past time");
        let current = (0..extent.height())
            .flat_map(|y| {
                (0..extent.width()).map(move |x| GradientProvider::pixel(output_time, x, y))
            })
            .collect::<Vec<_>>();
        let mixed = (0..extent.height())
            .flat_map(|y| {
                (0..extent.width()).map(move |x| {
                    let current = GradientProvider::pixel(output_time, x, y);
                    let past = GradientProvider::pixel(past_time, x, y);
                    [
                        (current[0] + past[0]) * 0.5,
                        (current[1] + past[1]) * 0.5,
                        (current[2] + past[2]) * 0.5,
                        1.0,
                    ]
                })
            })
            .collect::<Vec<_>>();
        let first_matte = crate::mask_raster::rasterize_mask_shape_f32(
            &mask_shape,
            extent.width(),
            extent.height(),
            2.5,
            1.0,
            0.8,
        )
        .expect("first full-frame matte");
        let second_matte = crate::mask_raster::rasterize_mask_shape_f32(
            &secondary_shape,
            extent.width(),
            extent.height(),
            1.25,
            -0.5,
            0.65,
        )
        .expect("second full-frame matte");
        let mut combined_matte =
            first_matte.into_iter().map(|alpha| [0.0, 0.0, 0.0, alpha]).collect::<Vec<_>>();
        let inverted_secondary = second_matte
            .into_iter()
            .map(|alpha| [0.0, 0.0, 0.0, 1.0 - alpha])
            .collect::<Vec<_>>();
        crate::execution::combine_alpha_masks_f32_in_place(
            &mut combined_matte,
            &inverted_secondary,
            crate::mask::MaskOp::Difference.into(),
        );
        let mut reference = current;
        for ((base, graded), matte) in reference.iter_mut().zip(&mixed).zip(&combined_matte) {
            let weight = matte[3] * amount;
            for channel in 0..3 {
                base[channel] = base[channel] * (1.0 - weight) + graded[channel] * weight;
            }
        }

        let mut direct_session = EffectExecutionSession::default();
        let mut direct_provider = GradientProvider::new(extent);
        let direct = direct_session
            .execute_temporal_roi_f32(&graph, &request, &mut direct_provider)
            .expect("direct Power Window tile");
        assert_eq!(
            direct.tile().pixels(),
            crop_frame(
                &reference,
                extent,
                partial_roi,
                &ExecutionCancellationToken::new(),
            )
            .expect("reference crop")
        );

        let full_request = EffectTemporalExecutionRequest::new(
            2,
            EffectExecutionContinuity::Continuous,
            output_time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let mask_rasters =
            PreparedMaskRasterSet::prepare(graph.graph(), extent, &full_request.cancellation)
                .expect("prepared Power Window geometry");
        let insufficient_budget = mask_rasters.retained_bytes() - 1;
        let mut rejected_session = EffectExecutionSession::new(
            EffectExecutionSessionConfig::uncached(insufficient_budget),
        );
        let mut rejected_provider = GradientProvider::new(extent);
        assert!(matches!(
            rejected_session.execute_temporal_f32(
                &graph,
                &full_request,
                &mut rejected_provider,
            ),
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes,
                budget_bytes,
            }) if required_bytes == mask_rasters.retained_bytes()
                && budget_bytes == insufficient_budget
        ));
        let output_bytes = reference.len() * std::mem::size_of::<[f32; 4]>();
        let budget = mask_rasters.retained_bytes() + output_bytes + 256;
        let mut tiled_session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(budget));
        let mut tiled_provider = GradientProvider::new(extent);
        let tiled = tiled_session
            .execute_temporal_f32(&graph, &full_request, &mut tiled_provider)
            .expect("tiled Power Window execution");
        assert!(tiled.execution_tiles() > 1);
        assert!(tiled.peak_working_bytes() <= budget);
        assert_eq!(tiled.tile().pixels(), reference);
    }

    #[test]
    fn current_time_dag_after_history_matches_reference_and_exact_live_set() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let color = |input, exposure| EffectGraphNodeKind::UnaryEffect {
            input,
            op: crate::EffectRenderOp::ColorAdjust {
                exposure,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
            },
        };
        let vignette = |input| EffectGraphNodeKind::UnaryEffect {
            input,
            op: crate::EffectRenderOp::Vignette { intensity: 0.63, feather: 0.37 },
        };
        let temporal_graph = bind_graph(
            EffectRenderGraph {
                nodes: vec![
                    EffectGraphNode {
                        id: EffectGraphNodeId(0),
                        kind: EffectGraphNodeKind::Source,
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(1),
                        kind: EffectGraphNodeKind::UnaryEffect {
                            input: EffectGraphNodeId(0),
                            op: crate::EffectRenderOp::TemporalFrameBlend {
                                sample_offset: past_offset(offset),
                                mix: 0.35,
                            },
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(2),
                        kind: color(EffectGraphNodeId(1), 0.4),
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(3),
                        kind: vignette(EffectGraphNodeId(1)),
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(4),
                        kind: EffectGraphNodeKind::Blend {
                            base: EffectGraphNodeId(2),
                            overlay: EffectGraphNodeId(3),
                            blend_mode: BlendMode::Dissolve,
                            opacity: 0.45,
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(5),
                        kind: color(EffectGraphNodeId(1), -0.2),
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(6),
                        kind: EffectGraphNodeKind::MultiInput {
                            inputs: vec![EffectGraphNodeId(4), EffectGraphNodeId(5)],
                            blend_mode: BlendMode::Normal,
                            opacity: 0.25,
                        },
                    },
                ],
                output: Some(EffectGraphNodeId(6)),
            },
            dag_contract(EffectTemporalSpan::Finite(offset)),
        );
        let reference_graph = bind_graph(
            EffectRenderGraph {
                nodes: vec![
                    EffectGraphNode {
                        id: EffectGraphNodeId(0),
                        kind: EffectGraphNodeKind::Source,
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(1),
                        kind: color(EffectGraphNodeId(0), 0.4),
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(2),
                        kind: vignette(EffectGraphNodeId(0)),
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(3),
                        kind: EffectGraphNodeKind::Blend {
                            base: EffectGraphNodeId(1),
                            overlay: EffectGraphNodeId(2),
                            blend_mode: BlendMode::Dissolve,
                            opacity: 0.45,
                        },
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(4),
                        kind: color(EffectGraphNodeId(0), -0.2),
                    },
                    EffectGraphNode {
                        id: EffectGraphNodeId(5),
                        kind: EffectGraphNodeKind::MultiInput {
                            inputs: vec![EffectGraphNodeId(3), EffectGraphNodeId(4)],
                            blend_mode: BlendMode::Normal,
                            opacity: 0.25,
                        },
                    },
                ],
                output: Some(EffectGraphNodeId(5)),
            },
            dag_contract(EffectTemporalSpan::None),
        );

        let extent = EffectFrameExtent::new(17, 11);
        let output_roi = EffectPixelRoi::new(7, 4, 5, 3);
        let output_time = TimelineTime::new(5, 4).expect("output time");
        let past_time = output_time.checked_sub(offset).expect("past time");
        let frame_seed = 0x51a7_i64;
        let mixed = (0..extent.height())
            .flat_map(|y| {
                (0..extent.width()).map(move |x| {
                    mix_straight_rgba(
                        GradientProvider::pixel(output_time, x, y),
                        GradientProvider::pixel(past_time, x, y),
                        0.35,
                    )
                })
            })
            .collect::<Vec<_>>();
        let reference = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(extent.width(), extent.height()),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mixed,
            ),
            &reference_graph,
            frame_seed,
        )
        .expect("current-frame DAG reference");
        let expected = crop_frame(
            &reference,
            extent,
            output_roi,
            &ExecutionCancellationToken::new(),
        )
        .expect("reference crop");

        let tile_bytes =
            checked_pixel_count(output_roi).expect("tile pixels") * std::mem::size_of::<[f32; 4]>();
        let exact_peak = tile_bytes * 3;
        let request = EffectTemporalExecutionRequest::new(
            31,
            EffectExecutionContinuity::Continuous,
            output_time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            output_roi,
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(frame_seed);
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: exact_peak,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut provider = GradientProvider::new(extent);
        let output = session
            .execute_temporal_roi_f32(&temporal_graph, &request, &mut provider)
            .expect("temporal DAG");
        assert_eq!(output.tile().pixels(), expected);
        assert_eq!(output.provider_requests(), 2);
        assert_eq!(output.peak_working_bytes(), exact_peak);

        let mut rejected = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: exact_peak - 1,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut rejected_provider = GradientProvider::new(extent);
        assert_eq!(
            rejected
                .execute_temporal_roi_f32(&temporal_graph, &request, &mut rejected_provider)
                .expect_err("one byte below exact live-set peak must fail"),
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: exact_peak,
                budget_bytes: exact_peak - 1,
            }
        );

        let full_request = EffectTemporalExecutionRequest::new(
            32,
            EffectExecutionContinuity::Continuous,
            output_time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(frame_seed);
        let full_demands =
            collect_temporal_frame_demands(&temporal_graph, &full_request).expect("full demands");
        let source_coverage_bytes = full_demands.coverage_bytes();
        let resolved = full_demands
            .requests()
            .iter()
            .copied()
            .map(|demand| {
                let roi = demand.input_roi().region();
                let pixels = (roi.y()..roi.y() + roi.height())
                    .flat_map(|y| {
                        (roi.x()..roi.x() + roi.width())
                            .map(move |x| GradientProvider::pixel(demand.time(), x, y))
                    })
                    .collect::<Vec<_>>();
                let tile = EffectFrameTileF32::new(
                    demand.time(),
                    demand.frame_extent(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    roi,
                    demand.time().numerator(),
                    pixels,
                )
                .expect("full source tile");
                (demand, tile)
            })
            .collect::<Vec<_>>();
        let frozen = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([23; 32]),
            full_demands,
            resolved,
        )
        .expect("full frozen source coverage");
        let full_output_bytes = reference.len() * std::mem::size_of::<[f32; 4]>();
        let tiled_budget = source_coverage_bytes + full_output_bytes + 3_504;
        assert!(tiled_budget < source_coverage_bytes + full_output_bytes * 3);
        let mut tiled_session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: tiled_budget,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut tiled_provider = frozen.clone();
        let tiled = tiled_session
            .execute_temporal_f32(&temporal_graph, &full_request, &mut tiled_provider)
            .expect("budget-driven temporal tiles");
        assert_eq!(tiled.tile().pixels(), reference.pixels());
        assert_eq!(tiled.execution_tiles(), 4);
        assert_eq!(tiled.provider_requests(), tiled.execution_tiles() * 2);
        let largest_tile_peak = 9 * 6 * std::mem::size_of::<[f32; 4]>() * 3;
        assert_eq!(
            tiled.peak_working_bytes(),
            source_coverage_bytes + full_output_bytes + largest_tile_peak
        );

        let mut cached_session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 16,
            max_cache_bytes: 1024 * 1024,
            max_working_bytes: tiled_budget,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut cached_provider = frozen.clone();
        let first_cached = cached_session
            .execute_temporal_f32(&temporal_graph, &full_request, &mut cached_provider)
            .expect("first tiled cache population");
        assert_eq!(first_cached.execution_tiles(), 4);
        let second_cached = cached_session
            .execute_temporal_f32(&temporal_graph, &full_request, &mut cached_provider)
            .expect("assembled output cache hit");
        assert_eq!(second_cached.tile().pixels(), reference.pixels());
        assert_eq!(second_cached.execution_tiles(), 0);
        assert_eq!(second_cached.provider_requests(), 0);
        assert_eq!(second_cached.peak_working_bytes(), 0);

        let publication_budget = source_coverage_bytes + full_output_bytes - 1;
        let mut publication_rejected = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: publication_budget,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut rejected_frozen = frozen;
        assert_eq!(
            publication_rejected
                .execute_temporal_f32(&temporal_graph, &full_request, &mut rejected_frozen,)
                .expect_err("full output publication must fit the shared grant"),
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: source_coverage_bytes + full_output_bytes,
                budget_bytes: publication_budget,
            }
        );
    }

    #[test]
    fn tiled_temporal_cancellation_never_publishes_a_partial_output() {
        struct CancelingProvider {
            inner: GradientProvider,
            cancellation: ExecutionCancellationToken,
            cancel_after: usize,
        }

        impl EffectTemporalFrameProvider for CancelingProvider {
            fn source_identity(
                &self,
            ) -> Result<EffectTemporalSourceIdentity, EffectTemporalFrameProviderError>
            {
                self.inner.source_identity()
            }

            fn retained_coverage_bytes(&self) -> usize {
                self.inner.retained_coverage_bytes()
            }

            fn copy_frame(
                &mut self,
                request: EffectTemporalFrameRequest,
                cancellation: &ExecutionCancellationToken,
                destination: &mut Vec<[f32; 4]>,
            ) -> Result<(), EffectTemporalFrameProviderError> {
                self.inner.copy_frame(request, cancellation, destination)?;
                if self.inner.requests.len() == self.cancel_after {
                    self.cancellation.cancel();
                }
                Ok(())
            }
        }

        let offset = TimelineTime::new(1, 2).expect("offset");
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: past_offset(offset),
                mix: 0.5,
            }],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(17, 11);
        let frame_bytes = 17 * 11 * std::mem::size_of::<[f32; 4]>();
        let budget = frame_bytes + 512;
        let cancellation = ExecutionCancellationToken::new();
        let request = EffectTemporalExecutionRequest::new(
            41,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            cancellation.clone(),
        );
        let mut provider = CancelingProvider {
            inner: GradientProvider::new(extent),
            cancellation,
            cancel_after: 3,
        };
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 16,
            max_cache_bytes: 4 * 1024 * 1024,
            max_working_bytes: budget,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });

        assert_eq!(
            session
                .execute_temporal_f32(&graph, &request, &mut provider)
                .expect_err("third source copy cancels the multi-tile attempt"),
            EffectTemporalExecutionError::Canceled
        );
        assert_eq!(provider.inner.requests.len(), 3);
        assert_eq!(session.diagnostics().cache_entries, 0);
    }

    #[test]
    fn excessive_temporal_tile_schedule_fails_before_source_copy() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: past_offset(offset),
                mix: 0.5,
            }],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(128, 128);
        let output_bytes = 128 * 128 * std::mem::size_of::<[f32; 4]>();
        let request = EffectTemporalExecutionRequest::new(
            42,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let mut provider = GradientProvider::new(extent);
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: output_bytes + 2 * std::mem::size_of::<[f32; 4]>(),
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });

        assert_eq!(
            session
                .execute_temporal_f32(&graph, &request, &mut provider)
                .expect_err("unsafe tile fan-out must fail during planning"),
            EffectTemporalExecutionError::TileScheduleLimitExceeded {
                limit: MAX_TEMPORAL_SCALAR_TILES,
            }
        );
        assert!(provider.requests.is_empty());
        assert_eq!(session.diagnostics().cache_entries, 0);
    }

    #[test]
    fn uhd_two_frame_temporal_plan_fits_the_standard_384_mib_grant() {
        let offset = TimelineTime::new(1, 24).expect("offset");
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: past_offset(offset),
                mix: 0.5,
            }],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(3_840, 2_160);
        let output_roi = extent.full_frame_roi();
        let request = EffectTemporalExecutionRequest::new(
            43,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            output_roi,
            ExecutionCancellationToken::new(),
        );
        let prepared = prepare_temporal_execution_inner(Arc::clone(&graph), &request, None)
            .expect("admitted program");
        let temporal_program = Arc::clone(&prepared.program);
        let demand = graph
            .plan_execution_demand(request.output_time, extent, output_roi)
            .expect("full-frame demand");
        let mask_rasters = HashMap::new();
        let source_coverage_bytes = collect_temporal_frame_demands(&graph, &request)
            .expect("demands")
            .coverage_bytes();
        let output_bytes = 3_840 * 2_160 * std::mem::size_of::<[f32; 4]>();
        let base_resident_bytes = source_coverage_bytes + output_bytes;
        let budget = 384 * 1024 * 1024;
        let direct_working = temporal_scalar_required_bytes(
            &temporal_program,
            &demand,
            &mask_rasters,
            &HashMap::new(),
            std::num::NonZeroUsize::MIN,
        )
        .expect("direct proof");
        assert!(base_resident_bytes <= budget);
        assert!(source_coverage_bytes + direct_working.required_bytes > budget);

        let tiles = plan_temporal_tiles(
            &graph,
            &request,
            &temporal_program,
            output_roi,
            base_resident_bytes,
            budget - base_resident_bytes,
            budget,
            &mask_rasters,
            &HashMap::new(),
            std::num::NonZeroUsize::MIN,
        )
        .expect("bounded UHD tile schedule");
        assert_eq!(tiles.len(), 64);
        assert!(tiles.iter().all(|tile| tile.width() == 480 && tile.height() == 270));
        assert_eq!(
            tiles
                .iter()
                .map(|tile| u64::from(tile.width()) * u64::from(tile.height()))
                .sum::<u64>(),
            u64::from(extent.width()) * u64::from(extent.height())
        );
        let tile_peak = 480 * 270 * std::mem::size_of::<[f32; 4]>() * 2;
        assert_eq!(base_resident_bytes + tile_peak, 402_278_400);
        assert!(base_resident_bytes + tile_peak <= budget);
    }

    #[test]
    fn frozen_batch_rejects_missing_and_stale_generation_tiles() {
        let offset = TimelineTime::new(1, 2).expect("offset");
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: past_offset(offset),
                mix: 0.5,
            }],
            temporal_contract(offset, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(2, 2);
        let request = EffectTemporalExecutionRequest::new(
            3,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let batch = collect_temporal_frame_demands(&graph, &request).expect("batch");
        assert_eq!(
            batch.coverage_bytes(),
            2 * 2 * 2 * std::mem::size_of::<[f32; 4]>()
        );
        assert!(matches!(
            PreparedTemporalFrameSet::prepare(
                EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([4; 32]),
                batch.clone(),
                [],
            ),
            Err(PreparedTemporalFrameSetError::MissingRequest { .. })
        ));

        let mut stale = batch.requests()[0];
        stale.generation = 2;
        let roi = stale.input_roi().region();
        let tile = EffectFrameTileF32::new(
            stale.time(),
            stale.frame_extent(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            roi,
            0,
            vec![[0.0; 4]; checked_pixel_count(roi).expect("pixel count")],
        )
        .expect("tile");
        assert!(matches!(
            PreparedTemporalFrameSet::prepare(
                EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([4; 32]),
                batch,
                [(stale, tile)],
            ),
            Err(PreparedTemporalFrameSetError::GenerationMismatch { expected: 3, actual: 2 })
        ));
    }

    #[test]
    fn direct_source_transfer_cannot_execute_with_a_temporal_cache_identity() {
        let graph = bind_linear(
            [crate::EffectRenderOp::Vignette { intensity: 0.4, feather: 0.6 }],
            temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(2, 2);
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let execution =
            PreparedEffectTemporalExecution::from_compiled(graph, &request).expect("prepare");
        let batch = execution.demands();
        let resolved = batch.requests().iter().copied().map(|demand| {
            let roi = demand.input_roi().region();
            let tile = EffectFrameTileF32::new(
                demand.time(),
                demand.frame_extent(),
                demand.sampling(),
                roi,
                0,
                vec![[0.25, 0.5, 1.0, 1.0]; checked_pixel_count(roi).unwrap()],
            )
            .unwrap();
            (demand, tile)
        });
        let mut transfer = PreparedTemporalFrameSet::prepare_uncached(batch.clone(), resolved)
            .expect("complete raw source");
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::default());
        assert!(matches!(
            session.execute_prepared_temporal_f32(&execution, &mut transfer),
            Err(EffectTemporalExecutionError::Provider(
                EffectTemporalFrameProviderError::Unavailable { .. }
            ))
        ));
        assert_eq!(transfer.into_frames().len(), batch.requests().len());
    }

    #[test]
    fn expanded_roi_scalar_reference_matches_full_frame_blur_crop() {
        let radius = 2.0;
        let contract = temporal_contract(
            TimelineTime::ZERO,
            EffectRoiPropagation::Expand { horizontal_pixels: 3, vertical_pixels: 3 },
        );
        let graph = bind_linear([crate::EffectRenderOp::GaussianBlur { radius }], contract);
        let extent = EffectFrameExtent::new(16, 12);
        let time = TimelineTime::new(3, 2).expect("time");
        let mut tiled_provider = GradientProvider::new(extent);
        let mut full_provider = GradientProvider::new(extent);
        let mut tiled_session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: 8 * 1024 * 1024,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut full_session = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: 8 * 1024 * 1024,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let tile_roi = EffectPixelRoi::new(6, 4, 3, 3);
        let tiled = tiled_session
            .execute_temporal_roi_f32(
                &graph,
                &EffectTemporalExecutionRequest::new(
                    1,
                    EffectExecutionContinuity::Continuous,
                    time,
                    extent,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    tile_roi,
                    ExecutionCancellationToken::new(),
                ),
                &mut tiled_provider,
            )
            .expect("tile");
        let full = full_session
            .execute_temporal_roi_f32(
                &graph,
                &EffectTemporalExecutionRequest::new(
                    1,
                    EffectExecutionContinuity::Continuous,
                    time,
                    extent,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    extent.full_frame_roi(),
                    ExecutionCancellationToken::new(),
                ),
                &mut full_provider,
            )
            .expect("full");
        assert_eq!(
            tiled.tile().pixels(),
            crop_frame(
                full.tile().pixels(),
                extent,
                tile_roi,
                &ExecutionCancellationToken::new(),
            )
            .expect("reference crop")
        );
        let halo = tiled_provider.requests[0]
            .exact_halo()
            .expect("Gaussian blur must expose its exact finite halo");
        assert_eq!(halo.left(), 3);
        assert_eq!(halo.top(), 3);
        assert_eq!(halo.right(), 3);
        assert_eq!(halo.bottom(), 3);
    }

    #[test]
    fn final_matte_feather_matches_full_frame_at_non_origin_roi() {
        let mut builder = crate::EffectGraphBuilderState::new();
        let source = builder.source();
        let graded =
            builder.append_unary(crate::EffectRenderOp::Vignette { intensity: 0.8, feather: 0.5 });
        let mask = builder.add_mask_source(
            crate::mask::MaskShape::Ellipse {
                center: glam::Vec2::new(0.41, 0.52),
                radii: glam::Vec2::new(0.21, 0.24),
            },
            0.0,
            0.0,
            0.85,
        );
        builder.set_current_output(mask);
        let feathered = builder.append_matte_feather(3.0).unwrap();
        let mix = builder.add_matte_mix(graded, source, feathered);
        builder.set_current_output(mix);
        let mut contract = dag_contract(EffectTemporalSpan::None);
        contract.roi_propagation =
            EffectRoiPropagation::Expand { horizontal_pixels: 3, vertical_pixels: 3 };
        let graph = bind_graph(builder.finish(), contract);
        let extent = EffectFrameExtent::new(29, 23);
        let roi = EffectPixelRoi::new(11, 8, 7, 5);
        let request = |output_roi| {
            EffectTemporalExecutionRequest::new(
                1,
                EffectExecutionContinuity::Continuous,
                TimelineTime::ONE,
                extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                output_roi,
                ExecutionCancellationToken::new(),
            )
        };
        let mut tile_provider = GradientProvider::new(extent);
        let tiled = EffectExecutionSession::default()
            .execute_temporal_roi_f32(&graph, &request(roi), &mut tile_provider)
            .unwrap();
        let full = EffectExecutionSession::default()
            .execute_temporal_roi_f32(
                &graph,
                &request(extent.full_frame_roi()),
                &mut GradientProvider::new(extent),
            )
            .unwrap();
        let expected = crop_frame(
            full.tile().pixels(),
            extent,
            roi,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
        for (actual, expected) in
            tiled.tile().pixels().iter().flatten().zip(expected.iter().flatten())
        {
            assert!(
                (actual - expected).abs() <= 1.0e-6,
                "{actual} != {expected}"
            );
        }
        assert_eq!(
            tile_provider.requests[0].input_roi().region(),
            EffectPixelRoi::new(8, 5, 13, 11)
        );
    }

    #[test]
    fn pixel_local_coordinate_effects_match_full_frame_crop() {
        let mut contract = temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal);
        contract.determinism = EffectDeterminism::FrameSeeded;
        let graph = bind_linear(
            [
                crate::EffectRenderOp::Vignette { intensity: 0.72, feather: 0.41 },
                crate::EffectRenderOp::Grain { amount: 0.37 },
            ],
            contract,
        );
        let extent = EffectFrameExtent::new(31, 19);
        let tile_roi = EffectPixelRoi::new(17, 9, 5, 4);
        let time = TimelineTime::new(11, 24).expect("time");
        let request = |roi| {
            EffectTemporalExecutionRequest::new(
                7,
                EffectExecutionContinuity::Continuous,
                time,
                extent,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                roi,
                ExecutionCancellationToken::new(),
            )
            .with_output_frame_seed(0x5a17)
        };
        let mut tile_provider = GradientProvider::new(extent);
        let mut full_provider = GradientProvider::new(extent);
        let mut tile_session = EffectExecutionSession::default();
        let mut full_session = EffectExecutionSession::default();

        let tile = tile_session
            .execute_temporal_roi_f32(&graph, &request(tile_roi), &mut tile_provider)
            .expect("coordinate-aware tile");
        let full = full_session
            .execute_temporal_roi_f32(
                &graph,
                &request(extent.full_frame_roi()),
                &mut full_provider,
            )
            .expect("full-frame reference");

        assert_eq!(
            tile.tile().pixels(),
            crop_frame(
                full.tile().pixels(),
                extent,
                tile_roi,
                &ExecutionCancellationToken::new(),
            )
            .expect("reference crop")
        );
    }

    #[test]
    fn exact_roi_working_set_scales_with_the_input_tile_and_accounts_for_kernel_scratch() {
        let radius = 2.0;
        let halo = crate::adjustment::gaussian_blur_input_halo(radius).expect("finite halo");
        let graph = bind_linear(
            [crate::EffectRenderOp::GaussianBlur { radius }],
            temporal_contract(
                TimelineTime::ZERO,
                EffectRoiPropagation::Expand { horizontal_pixels: halo, vertical_pixels: halo },
            ),
        );
        let extent = EffectFrameExtent::new(3_840, 2_160);
        let output_roi = EffectPixelRoi::new(1_000, 700, 8, 8);
        let input_width = output_roi.width() + halo * 2;
        let input_height = output_roi.height() + halo * 2;
        let tile_bytes =
            input_width as usize * input_height as usize * std::mem::size_of::<[f32; 4]>();
        // The source buffer becomes the unary output in place. Peak residency
        // is one retained tile plus either the provider tile during cloning or
        // Gaussian's same-sized scratch image.
        let exact_peak = tile_bytes * 2;
        let request = EffectTemporalExecutionRequest::new(
            23,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            output_roi,
            ExecutionCancellationToken::new(),
        );

        let mut admitted = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: exact_peak,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut provider = GradientProvider::new(extent);
        let output = admitted
            .execute_temporal_roi_f32(&graph, &request, &mut provider)
            .expect("tile-sized working budget");
        assert_eq!(output.peak_working_bytes(), exact_peak);
        assert!(
            output.peak_working_bytes()
                < extent.width() as usize
                    * extent.height() as usize
                    * std::mem::size_of::<[f32; 4]>(),
            "a small ROI must not materialize even one complete 4K working frame"
        );

        let mut rejected = EffectExecutionSession::new(EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes: exact_peak - 1,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        });
        let mut rejected_provider = GradientProvider::new(extent);
        assert_eq!(
            rejected
                .execute_temporal_roi_f32(&graph, &request, &mut rejected_provider)
                .expect_err("kernel scratch above the exact budget must be rejected"),
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: exact_peak,
                budget_bytes: exact_peak - 1,
            }
        );
    }

    #[test]
    fn exact_temporal_output_preserves_its_allocation() {
        let graph = bind_linear(
            [],
            temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(11, 7);
        let time = TimelineTime::ONE;
        let roi = EffectPixelRoi::new(2, 1, 5, 3);
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            time,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            roi,
            ExecutionCancellationToken::new(),
        );
        let mut provider = GradientProvider::new(extent);
        let output = EffectExecutionSession::default()
            .execute_temporal_roi_f32(&graph, &request, &mut provider)
            .expect("exact source-only temporal output");
        assert_eq!(output.provider_requests(), 1);
        assert_eq!(output.tile().roi(), roi);
        assert_eq!(
            output.tile().pixels()[0],
            GradientProvider::pixel(time, roi.x(), roi.y())
        );
        assert_eq!(
            Some(output.tile().pixels().as_ptr()),
            provider.last_destination
        );
    }

    #[test]
    fn output_publication_is_part_of_the_working_set_budget() {
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: TimelineTime::ZERO,
                mix: 0.5,
            }],
            temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(4, 2);
        let frame_bytes = 8 * std::mem::size_of::<[f32; 4]>();
        let exact_peak = frame_bytes * 2;
        let request = EffectTemporalExecutionRequest::new(
            29,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let config = |max_working_bytes| EffectExecutionSessionConfig {
            max_processor_instances: 0,
            max_processor_bytes: 0,
            max_cache_entries: 0,
            max_cache_bytes: 0,
            max_working_bytes,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
        };

        let mut admitted = EffectExecutionSession::new(config(exact_peak));
        let mut provider = GradientProvider::new(extent);
        let output = admitted
            .execute_temporal_roi_f32(&graph, &request, &mut provider)
            .expect("publication budget");
        assert_eq!(output.peak_working_bytes(), exact_peak);
        assert_eq!(output.provider_requests(), 1);

        let mut rejected = EffectExecutionSession::new(config(exact_peak - 1));
        let mut rejected_provider = GradientProvider::new(extent);
        assert_eq!(
            rejected
                .execute_temporal_roi_f32(&graph, &request, &mut rejected_provider)
                .expect_err("Arc publication must not bypass the byte grant"),
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: exact_peak,
                budget_bytes: exact_peak - 1,
            }
        );
    }

    #[test]
    fn empty_spatial_demands_prepare_no_source_frames_under_any_roi_policy() {
        let extent = EffectFrameExtent::new(4, 3);
        for policy in [
            EffectRoiPropagation::PixelLocal,
            EffectRoiPropagation::Expand { horizontal_pixels: 2, vertical_pixels: 3 },
            EffectRoiPropagation::FullFrame,
            EffectRoiPropagation::UnknownRequiresFullFrame,
        ] {
            let graph = bind_linear(
                [crate::EffectRenderOp::TemporalFrameBlend {
                    sample_offset: TimelineTime::ZERO,
                    mix: 0.5,
                }],
                temporal_contract(TimelineTime::ZERO, policy),
            );
            for (extent, roi) in [
                (extent, EffectPixelRoi::new(0, 0, 0, 0)),
                (extent, EffectPixelRoi::new(1, 1, 0, 1)),
                (extent, EffectPixelRoi::new(1, 1, 1, 0)),
                (extent, EffectPixelRoi::new(extent.width() + 1, 0, 1, 1)),
                (
                    EffectFrameExtent::new(0, 3),
                    EffectPixelRoi::new(0, 0, 1, 1),
                ),
            ] {
                let request = EffectTemporalExecutionRequest::new(
                    37,
                    EffectExecutionContinuity::Continuous,
                    TimelineTime::ONE,
                    extent,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    roi,
                    ExecutionCancellationToken::new(),
                );
                let demands = collect_temporal_frame_demands(&graph, &request).unwrap();
                assert!(demands.is_empty(), "{policy:?}, {extent:?}, {roi:?}");
                assert_eq!(demands.coverage_bytes(), 0);
            }
        }
    }

    #[test]
    fn empty_output_preserves_the_bound_frame_seed_without_fetching() {
        let graph = bind_linear(
            [crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: TimelineTime::ZERO,
                mix: 0.5,
            }],
            temporal_contract(TimelineTime::ZERO, EffectRoiPropagation::PixelLocal),
        );
        let extent = EffectFrameExtent::new(4, 2);
        let request = EffectTemporalExecutionRequest::new(
            37,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectPixelRoi::new(0, 0, 0, 0),
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(0x5eed);
        let mut session = EffectExecutionSession::default();
        let mut provider = GradientProvider::new(extent);

        let output = session
            .execute_temporal_roi_f32(&graph, &request, &mut provider)
            .expect("empty output");

        assert_eq!(output.tile().frame_seed(), 0x5eed);
        assert!(output.tile().pixels().is_empty());
        assert_eq!(output.provider_requests(), 0);
        assert!(provider.requests.is_empty());
    }

    #[test]
    fn temporal_nonuniform_sampling_survives_roi_and_isolates_result_cache() {
        let graph = bind_linear(
            [crate::EffectRenderOp::GaussianBlur { radius: 2.0 }],
            temporal_contract(
                TimelineTime::ZERO,
                EffectRoiPropagation::Expand { horizontal_pixels: 3, vertical_pixels: 3 },
            ),
        );
        let extent = EffectFrameExtent::new(16, 12);
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            extent,
            sampling,
            EffectPixelRoi::new(4, 3, 3, 2),
            ExecutionCancellationToken::new(),
        );
        assert_eq!(request.sampling(), sampling);
        let mut provider = GradientProvider::new(extent);
        let mut session = EffectExecutionSession::default();
        let first = session.execute_temporal_roi_f32(&graph, &request, &mut provider).unwrap();
        assert_eq!(first.tile().sampling(), sampling);
        assert_eq!(first.tile().roi(), request.output_roi());
        assert!(provider.requests.iter().all(|demand| demand.sampling() == sampling));
        let calls = provider.requests.len();
        assert!(calls > 0);
        let cached = session.execute_temporal_roi_f32(&graph, &request, &mut provider).unwrap();
        assert_eq!(cached.tile().sampling(), sampling);
        assert_eq!(cached.tile().pixels(), first.tile().pixels());
        assert_eq!(provider.requests.len(), calls);
        let changed = EffectTemporalExecutionRequest {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            ..request
        };
        let other = session.execute_temporal_roi_f32(&graph, &changed, &mut provider).unwrap();
        assert_ne!(first.cache_identity(), other.cache_identity());
        assert_eq!(other.tile().sampling(), changed.sampling());
        assert!(provider.requests.len() > calls);
    }

    #[test]
    fn prepared_temporal_tiles_refuse_sampling_relabel_at_nonzero_roi() {
        let extent = EffectFrameExtent::new(8, 6);
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(3, 4),
            ],
        )
        .unwrap();
        let roi = EffectPixelRoi::new(2, 1, 3, 2);
        let request = EffectTemporalFrameRequest {
            generation: 7,
            time: TimelineTime::ZERO,
            frame_extent: extent,
            sampling,
            input_roi: EffectInputRoi::Exact(roi),
            exact_halo: None,
            precision: EffectWorkingPrecision::Float32,
        };
        let pixels = vec![[0.25, 0.5, 0.75, 1.0]; 6];
        let wrong = EffectFrameTileF32::new(
            request.time(),
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            roi,
            9,
            pixels.clone(),
        )
        .unwrap();
        assert!(matches!(
            validate_provider_tile(&wrong, request),
            Err(EffectTemporalFrameProviderError::InvalidTile { .. })
        ));
        let tile =
            EffectFrameTileF32::new(request.time(), extent, sampling, roi, 9, pixels.clone())
                .unwrap();
        assert_eq!(tile.sampling(), sampling);
        validate_provider_tile(&tile, request).unwrap();
        let batch = EffectTemporalFrameDemandBatch {
            generation: 7,
            requests: Arc::from([request]),
            coverage_bytes: 6 * std::mem::size_of::<[f32; 4]>(),
        };
        let mut frames = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([17; 32]),
            batch,
            [(request, tile)],
        )
        .unwrap();
        let mut copied = Vec::with_capacity(6);
        let changed = EffectTemporalFrameRequest {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            ..request
        };
        assert!(frames
            .copy_frame(changed, &ExecutionCancellationToken::new(), &mut copied)
            .is_err());
        assert!(copied.is_empty());
        frames
            .copy_frame(request, &ExecutionCancellationToken::new(), &mut copied)
            .unwrap();
        assert_eq!(copied, pixels);
    }

    #[test]
    fn cancellation_and_generation_rotation_never_reuse_old_output() {
        let graph = bind_linear(
            [crate::EffectRenderOp::GaussianBlur { radius: 2.0 }],
            temporal_contract(
                TimelineTime::ZERO,
                EffectRoiPropagation::Expand { horizontal_pixels: 3, vertical_pixels: 3 },
            ),
        );
        let extent = EffectFrameExtent::new(2, 2);
        let mut provider = GradientProvider::new(extent);
        let mut session = EffectExecutionSession::default();
        let canceled = ExecutionCancellationToken::new();
        canceled.cancel();
        let canceled_request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            canceled,
        );
        assert!(matches!(
            session.execute_temporal_roi_f32(&graph, &canceled_request, &mut provider),
            Err(EffectTemporalExecutionError::Canceled)
        ));
        assert_eq!(session.diagnostics().generation, None);
        assert!(provider.requests.is_empty());

        let first = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Continuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        session
            .execute_temporal_roi_f32(&graph, &first, &mut provider)
            .expect("first generation");
        let first_request_count = provider.requests.len();
        session
            .execute_temporal_roi_f32(&graph, &first, &mut provider)
            .expect("same-generation cache");
        assert_eq!(provider.requests.len(), first_request_count);

        let second = EffectTemporalExecutionRequest::new(
            2,
            EffectExecutionContinuity::Discontinuous,
            TimelineTime::ZERO,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        session
            .execute_temporal_roi_f32(&graph, &second, &mut provider)
            .expect("new generation");
        assert!(provider.requests.len() > first_request_count);
    }

    fn auto_correct_temporal_contract(span: TimelineTime) -> EffectExecutionContract {
        EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(span),
                future: EffectTemporalSpan::Finite(span),
            },
            roi_propagation: EffectRoiPropagation::FullFrame,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        }
    }

    #[test]
    fn auto_correct_temporal_window_projection_uses_one_current_edge_and_ordered_neighbours() {
        let now = TimelineTime::new(10, 25).expect("time");
        let past = TimelineTime::new(9, 25).expect("time");
        let future = TimelineTime::new(11, 25).expect("time");
        let grade = crate::AutoCorrectGrade::new(0.1, 0.0, 0.1, 0.1, 0.0, 35.0).expect("grade");
        let plan = crate::AutoCorrectTemporalPlan::new(
            [
                TimelineTime::new(-1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("plan");
        let contract = auto_correct_temporal_contract(TimelineTime::ONE);
        let graph = bind_linear(
            [crate::EffectRenderOp::AutoCorrectTemporal { grade, plan }],
            contract,
        );
        let program = prepare_temporal_value_program(graph, now, 0, None).expect("program");
        assert_eq!(program.temporal_nodes(), 1);
        let root = program.root();
        assert!(matches!(
            root,
            TemporalValueAddress::Graph { context: 0, node_id: EffectGraphNodeId(1) }
        ));
        let TemporalReads::Window { samples, len } = program.temporal_reads(root).expect("reads")
        else {
            panic!("AutoCorrectTemporal must project to TemporalReads::Window");
        };
        assert_eq!(len, 3);
        assert_eq!(samples[0], Some(TemporalValueAddress::Source(past)));
        assert_eq!(
            samples[1], None,
            "the zero shift is the ordinary current input edge"
        );
        assert_eq!(samples[2], Some(TemporalValueAddress::Source(future)));
        assert_eq!(samples[3], None);
        assert_eq!(samples[4], None);
        assert_eq!(program.temporal_sample(root), None);
        let mut source_times = program.source_times().to_vec();
        source_times.sort();
        assert_eq!(source_times, [past, now, future]);
        let uses = program.use_counts();
        assert_eq!(uses.get(&TemporalValueAddress::Source(now)), Some(&1));
        assert_eq!(uses.get(&TemporalValueAddress::Source(past)), Some(&1));
        assert_eq!(uses.get(&TemporalValueAddress::Source(future)), Some(&1));
        assert_eq!(
            uses.get(&root),
            None,
            "the root output is a use-count sink, not an extra current read"
        );
        let reads = program.temporal_reads(root).expect("reads");
        assert_eq!(
            reads.values().collect::<Vec<_>>(),
            [
                TemporalValueAddress::Source(past),
                TemporalValueAddress::Source(future)
            ],
            "Window::values yields only neighbour addresses"
        );

        // A repeated preparation of the same window produces the same fingerprint.
        let second_grade =
            crate::AutoCorrectGrade::new(0.1, 0.0, 0.1, 0.1, 0.0, 35.0).expect("grade");
        let second_plan = crate::AutoCorrectTemporalPlan::new(
            [
                TimelineTime::new(-1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("plan");
        let second_graph =
            bind_linear(
                [crate::EffectRenderOp::AutoCorrectTemporal {
                    grade: second_grade,
                    plan: second_plan,
                }],
                contract,
            );
        let second = prepare_temporal_value_program(second_graph, now, 0, None).expect("program");
        assert_eq!(program.fingerprint(), second.fingerprint());
        let changed_plan = crate::AutoCorrectTemporalPlan::new(
            [
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::new(2, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("different valid plan");
        let changed_graph = bind_linear(
            [crate::EffectRenderOp::AutoCorrectTemporal { grade, plan: changed_plan }],
            contract,
        );
        let changed = prepare_temporal_value_program(changed_graph, now, 0, None).expect("program");
        assert_ne!(
            program.fingerprint(),
            changed.fingerprint(),
            "a different resolved shift set must change the v2 program fingerprint"
        );

        // A one-sample plan owns exactly one current use and no neighbour.
        let one_plan =
            crate::AutoCorrectTemporalPlan::new([TimelineTime::ZERO; 5], 1).expect("one");
        let one_graph = bind_linear(
            [crate::EffectRenderOp::AutoCorrectTemporal { grade, plan: one_plan }],
            contract,
        );
        let one_program = prepare_temporal_value_program(one_graph, now, 0, None).expect("program");
        let one_root = one_program.root();
        let TemporalReads::Window { samples, len } =
            one_program.temporal_reads(one_root).expect("reads")
        else {
            panic!("expected Window");
        };
        assert_eq!(len, 1);
        assert!(samples.iter().all(Option::is_none));
        assert_eq!(one_program.source_times(), [now]);
        assert_eq!(
            one_program.use_counts().get(&TemporalValueAddress::Source(now)),
            Some(&1),
            "the current frame is counted once, never twice"
        );
        assert_eq!(one_program.temporal_nodes(), 1);
    }

    #[test]
    fn auto_correct_temporal_malformed_plan_and_window_shapes_fail_typed() {
        let now = TimelineTime::new(10, 25).expect("time");
        let contract = auto_correct_temporal_contract(TimelineTime::ONE);
        let grade = crate::AutoCorrectGrade::new(0.1, 0.0, 0.1, 0.1, 0.0, 35.0).expect("grade");
        let malformed_plan = crate::auto_correct::auto_correct_temporal_plan_for_test(
            [
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        );
        let graph = bind_linear(
            [crate::EffectRenderOp::AutoCorrectTemporal { grade, plan: malformed_plan }],
            contract,
        );
        let error = prepare_temporal_value_program(graph, now, 0, None)
            .expect_err("a malformed plan must fail during projection");
        assert!(
            matches!(
                error,
                EffectTemporalExecutionError::InvalidTemporalOperation { reason }
                    if reason == "auto correct temporal plan is invalid"
            ),
            "{error:?}"
        );

        let plan = crate::AutoCorrectTemporalPlan::new(
            [
                TimelineTime::new(-1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        )
        .expect("plan");
        let past = TemporalValueAddress::Source(TimelineTime::new(9, 25).expect("time"));
        let future = TemporalValueAddress::Source(TimelineTime::new(11, 25).expect("time"));
        let valid = [Some(past), None, Some(future), None, None];
        assert_eq!(
            validate_auto_correct_temporal_window(&plan, &valid, 3).expect("valid window"),
            1
        );
        let cases = [
            (valid, 2_u8),
            ([Some(past), Some(past), Some(future), None, None], 3_u8),
            ([None, None, Some(future), None, None], 3_u8),
            ([Some(past), None, None, None, None], 3_u8),
            ([Some(past), None, Some(future), Some(future), None], 3_u8),
        ];
        for (samples, len) in cases {
            let error = validate_auto_correct_temporal_window(&plan, &samples, len)
                .expect_err("malformed Window/plan shape must fail typed");
            assert!(
                matches!(
                    error,
                    EffectTemporalExecutionError::InvalidGraphLiveness { .. }
                ),
                "{error:?}"
            );
        }
        let malformed_plan = crate::auto_correct::auto_correct_temporal_plan_for_test(
            [
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::new(1, 25).expect("time"),
                TimelineTime::ZERO,
                TimelineTime::ZERO,
            ],
            3,
        );
        assert!(matches!(
            validate_auto_correct_temporal_window(&malformed_plan, &valid, 3),
            Err(EffectTemporalExecutionError::InvalidGraphLiveness { .. })
        ));
    }
}
