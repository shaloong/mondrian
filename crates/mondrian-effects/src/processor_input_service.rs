//! Invocation-borrowed source planning/materialization, never factory state.
use super::*;
use crate::{
    CompiledEffectStageBinding, EffectFrameExtent, EffectFrameTileF32, EffectPixelRoi,
    EffectTemporalExecutionError, PreparedEffectTemporalExecution, PreparedTemporalFrameSet,
};

#[path = "processor_input_image.rs"]
mod producer_image;

#[cfg(test)]
#[path = "processor_input_service_tests.rs"]
mod tests;

/// Spatial demand on the requested image's pixel plane, independent of the
/// project canvas. Resolve against that image's actual origin and extent;
/// temporal images may have different geometry from the entering frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectProcessorInputRegion {
    /// Request the complete actual image, including a changed temporal RoD.
    FullFrame,
    /// Half-open bounds in raster row order (X rightwards, Y downwards).
    /// Signed coordinates preserve off-origin images;
    /// equal edges describe empty work, while reversed edges are invalid.
    PixelBounds {
        /// Inclusive lower X/Y edges.
        min: [i32; 2],
        /// Exclusive upper X/Y edges.
        max: [i32; 2],
    },
}

impl EffectProcessorInputRegion {
    /// Reject reversed bounds before an image is selected.
    pub fn validate(self) -> std::result::Result<(), EffectTemporalExecutionError> {
        if let Self::PixelBounds { min, max } = self
            && (min[0] > max[0] || min[1] > max[1])
        {
            return Err(unavailable("processor input bounds are reversed"));
        }
        Ok(())
    }

    /// Intersect with an actual image and express the result in its local ROI
    /// coordinates. No rounding, sampling conversion or current-frame clamp is
    /// performed. Intermediate subtraction uses the complete signed range.
    pub fn pixel_roi(
        self,
        extent: EffectFrameExtent,
        origin: [i32; 2],
    ) -> std::result::Result<EffectPixelRoi, EffectTemporalExecutionError> {
        self.validate()?;
        let Self::PixelBounds { min, max } = self else {
            return Ok(extent.full_frame_roi());
        };
        let axis = |axis: usize, length: u32| {
            let start =
                (i64::from(min[axis]) - i64::from(origin[axis])).clamp(0, i64::from(length));
            let end = (i64::from(max[axis]) - i64::from(origin[axis])).clamp(0, i64::from(length));
            let start = u32::try_from(start)
                .map_err(|_| unavailable("processor input origin is not representable"))?;
            let length = u32::try_from(end - i64::from(start))
                .map_err(|_| unavailable("processor input span is not representable"))?;
            Ok::<_, EffectTemporalExecutionError>((start, length))
        };
        let (x, width) = axis(0, extent.width())?;
        let (y, height) = axis(1, extent.height())?;
        Ok(EffectPixelRoi::new(x, y, width, height))
    }
}

/// One exact input demand in its compiler-bound author clock and actual image coordinates.
/// Generation, continuity and cancellation still come from the bound scheduler.
#[derive(Debug, Clone, Copy)]
pub struct EffectProcessorInputRequest {
    /// Exact author time, already adapted from the external format. A Definition
    /// input uses Clip time; named inputs retain their explicit compiled clock.
    pub time: mondrian_core::TimelineTime,
    /// Current complete input raster, independent of project canvas geometry.
    /// The source scheduler owns the actual shape at the requested time.
    pub frame_extent: EffectFrameExtent,
    /// Spatial demand, resolved only after selecting the actual source image.
    /// The returned execution must produce exactly this clamped output ROI.
    pub region: EffectProcessorInputRegion,
    /// Actual incoming value representation; a service must refuse unsupported
    /// associations rather than silently normalize or clamp native Float alpha.
    pub format: crate::EffectValueFormat,
    /// Actual source sample shape and X/Y density.
    pub sampling: mondrian_core::ImageSampling,
    /// This subrequest can only shorten the owning attempt's deadline.
    pub deadline: std::time::Instant,
}

/// A producer's explicit support declaration for one selected source image.
/// Generic allocation-only layouts without support are not evidence for either
/// case. Raster is a producer guarantee, not a missing-metadata fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectProcessorInputSupport {
    /// The complete selected raster defines support, including raster-empty images.
    Raster,
    /// Exact support and integer reference on the producer's shared raster plane.
    Producer(crate::EffectImageSupport),
}

/// Exact image selected by the original input scheduler, independent of the
/// current image's geometry. Coordinates use the shared raster convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectProcessorInputImage {
    /// Requested author time on the bound input's original clock.
    pub time: mondrian_core::TimelineTime,
    /// Complete selected raster, before intersecting the requested region.
    pub extent: EffectFrameExtent,
    /// Actual image sampling selected by its scheduler.
    pub sampling: mondrian_core::ImageSampling,
    /// Actual image representation; different associations are never relabeled.
    pub format: crate::EffectValueFormat,
    /// Exact clamped local output region.
    pub roi: EffectPixelRoi,
    /// Top-left image origin in the same signed raster plane as PixelBounds.
    pub origin: [i32; 2],
    /// Producer-declared support, independent of this selected backing.
    pub support: EffectProcessorInputSupport,
}

/// Result from the original producer, after source-loan and resource checks.
/// Absence has no Tile or pixel backing. Its optional representation is an
/// independent original port fact, never inferred from the consumer's staging.
pub enum ResolvedEffectProcessorInput {
    Image {
        tile: EffectFrameTileF32,
        origin: [i32; 2],
        support: EffectProcessorInputSupport,
    },
    Absent {
        representation: Option<(crate::EffectValueFormat, mondrian_core::ImageSampling)>,
    },
}

impl ResolvedEffectProcessorInput {
    /// For consumers that require image data and do not use absent-port facts.
    pub fn into_image(self) -> Option<(EffectFrameTileF32, [i32; 2])> {
        match self {
            Self::Image { tile, origin, .. } => Some((tile, origin)),
            Self::Absent { .. } => None,
        }
    }
}

/// Scheduler-prepared input work that cannot be expressed as a Clip Effect
/// graph, for example a complete ordered Timeline composite. Preparation owns
/// immutable plans/frozen sources, never a second execution Session or cache.
/// It must retain the original attempt's time/cancellation/resource authority.
pub trait EffectProcessorInputWork {
    /// Exact immutable image selected during preparation.
    fn image(&self) -> EffectProcessorInputImage;
    /// Complete simultaneously live owned source backing. The service must
    /// admit this before allocating/materializing it. Shared immutable compiler
    /// data follows its existing owner; it is not another source-frame copy.
    fn retained_source_bytes(&self) -> usize;
    /// Execute after the source-service loan is restored. `held_bytes` includes
    /// the caller's backing, these frozen sources and this work's allocation.
    /// Obtain a transient grant before allocating additional buffers; nested
    /// Effect work must use these same resources and Control. No output cache
    /// identity is invented for this invocation-local value.
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectFrameTileF32, EffectTemporalExecutionError>;
}

/// One scheduler-prepared input. Legacy temporal work stays inline; other
/// host-owned programs use the same two-phase source-service execution path.
// Retain the existing inline temporal value: boxing it would add an allocation
// to every native Source fetch. Only cross-crate host work needs type erasure.
#[allow(clippy::large_enum_variant)]
pub enum PreparedEffectProcessorInput {
    /// The original producer proved that the complete selected input has no
    /// image at this exact time. This is neither an empty spatial demand nor a
    /// failed/unknown source. Raw-source bounds alone cannot prove absence of
    /// an effect prefix or a composite. No work or pixel backing is retained.
    Absent {
        time: mondrian_core::TimelineTime,
        /// Independently known original format/sampling, if available even
        /// without an image. Missing facts stay unknown; request defaults are
        /// not evidence of the producer's representation.
        representation: Option<(crate::EffectValueFormat, mondrian_core::ImageSampling)>,
    },
    /// The original bounded temporal program and frozen source values.
    Temporal {
        execution: PreparedEffectTemporalExecution,
        frames: PreparedTemporalFrameSet,
        origin: [i32; 2],
        support: EffectProcessorInputSupport,
    },
    /// Other programs are constructed through the admitted from_work entry.
    #[non_exhaustive]
    Host {
        work: Box<dyn EffectProcessorInputWork>,
        allocation_bytes: usize,
    },
}

impl PreparedEffectProcessorInput {
    /// Preserve the existing raster-defined temporal program and frozen frame ownership.
    pub fn temporal(
        execution: PreparedEffectTemporalExecution,
        frames: PreparedTemporalFrameSet,
        origin: [i32; 2],
    ) -> Self {
        Self::Temporal {
            execution,
            frames,
            origin,
            support: EffectProcessorInputSupport::Raster,
        }
    }

    /// Admit the complete prepared source backing and work allocation before
    /// boxing host work. Sources themselves must already have been admitted
    /// before materialization; this constructor does not authorize late grants.
    pub fn from_work<W: EffectProcessorInputWork + 'static>(
        work: W,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
    ) -> std::result::Result<Self, EffectTemporalExecutionError> {
        let allocation_bytes = std::mem::size_of::<W>();
        let bytes = work
            .retained_source_bytes()
            .checked_add(allocation_bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(bytes)?;
        Ok(Self::Host { work: Box::new(work), allocation_bytes })
    }

    /// Exact immutable image, or the producer's explicit absence result.
    pub fn image(&self) -> Option<EffectProcessorInputImage> {
        match self {
            Self::Absent { .. } => None,
            Self::Temporal { execution, origin, support, .. } => {
                let request = execution.request();
                Some(EffectProcessorInputImage {
                    time: request.output_time(),
                    extent: request.frame_extent(),
                    sampling: request.sampling(),
                    format: crate::temporal_execution::temporal_coverage_format(),
                    roi: request.output_roi(),
                    origin: *origin,
                    support: *support,
                })
            }
            Self::Host { work, .. } => Some(work.image()),
        }
    }

    /// Simultaneously owned preparation, including its boxed host work. Shared
    /// immutable compiler data remains charged by its existing owner.
    pub fn retained_source_bytes(&self) -> usize {
        match self {
            Self::Absent { .. } => 0,
            Self::Temporal { frames, .. } => frames.retained_coverage_bytes(),
            Self::Host { work, allocation_bytes } => {
                work.retained_source_bytes().saturating_add(*allocation_bytes)
            }
        }
    }

    /// Execute after the source loan has returned, using the caller's existing
    /// bank and Control. `held_bytes` excludes this preparation's own backing;
    /// that backing is added exactly once here. Explicit absence has no work.
    pub fn execute(
        self,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        match self {
            Self::Absent { .. } => Err(unavailable("absent input has no image work to execute")),
            Self::Temporal { execution, frames, .. } => {
                if let Some(tile) =
                    execution.try_forward_source(&frames, resources, held_bytes, control)?
                {
                    return Ok(tile);
                }
                resources
                    .execute_input_with_sources(
                        &execution,
                        crate::temporal_execution::ScalarSources::Invocation(frames),
                        held_bytes,
                        control,
                    )
                    .map(|output| output.into_tile())
            }
            Self::Host { work, allocation_bytes } => {
                let held = held_bytes
                    .checked_add(work.retained_source_bytes())
                    .and_then(|bytes| bytes.checked_add(allocation_bytes))
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                work.execute(resources, held, control)
            }
        }
    }
}

/// A source recipe whose exact image metadata needs the original execution bank.
/// The service freezes this work only; preparation runs after its loan returns.
/// Do not create another Session/cache or infer metadata from the waiting image.
pub trait EffectProcessorInputPreparationWork {
    /// Owned frozen backing, excluding this work's boxed allocation. Admit it
    /// before allocating, as for ordinary prepared source work.
    fn retained_source_bytes(&self) -> usize;

    /// Resolve the original producer into an ordinary prepared input. This may
    /// acquire instance metadata or fulfill demanded upstream images using the
    /// restored service and original bank. Obtain `context.admit` before new
    /// source backing; carry the original Control/scope through nested work.
    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError>;
}

/// Invocation-local preparation grant on the existing bank. The frozen recipe
/// and caller remain live until preparation returns; new backing is additional.
pub struct EffectProcessorInputPreparationContext<'borrow, 'resources> {
    resources: &'borrow mut EffectProcessorResources<'resources>,
    held_bytes: usize,
    admitted_source_bytes: usize,
}

impl<'resources> EffectProcessorInputPreparationContext<'_, 'resources> {
    /// Account for simultaneously retained new source backing before allocation.
    /// Repeated grants are high-water bounds, not independent reservations.
    pub fn admit(&mut self, bytes: usize) -> std::result::Result<(), EffectTemporalExecutionError> {
        let total = self
            .held_bytes
            .checked_add(bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        self.resources.acquire_transient(total).map_err(|error| {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: error.required_bytes,
                budget_bytes: error.available_bytes,
            }
        })?;
        self.admitted_source_bytes = self.admitted_source_bytes.max(bytes);
        Ok(())
    }

    /// Caller, frozen preparation and all currently granted new source backing.
    /// Include this in nested work's original resource accounting.
    pub fn held_bytes(&self) -> usize {
        self.held_bytes
            .checked_add(self.admitted_source_bytes)
            .expect("admitted preparation backing has a representable total")
    }

    /// Borrow the original bank after the source-service loan has returned.
    pub fn resources(&mut self) -> &mut EffectProcessorResources<'resources> {
        self.resources
    }
}

/// Exact metadata is either already prepared or resolved after source borrowing
/// ends. Unknown metadata is never represented as an absent/empty image.
// Keep the ordinary temporal value inline; ready paths add no heap allocation.
#[allow(clippy::large_enum_variant)]
pub enum EffectProcessorInputPreparation {
    Ready(PreparedEffectProcessorInput),
    #[non_exhaustive]
    Deferred {
        work: Box<dyn EffectProcessorInputPreparationWork>,
        allocation_bytes: usize,
    },
}

impl From<PreparedEffectProcessorInput> for EffectProcessorInputPreparation {
    fn from(input: PreparedEffectProcessorInput) -> Self {
        Self::Ready(input)
    }
}

impl EffectProcessorInputPreparation {
    /// Admit frozen recipe backing and its box before allocating the box.
    pub fn deferred<W: EffectProcessorInputPreparationWork + 'static>(
        work: W,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
    ) -> std::result::Result<Self, EffectTemporalExecutionError> {
        let allocation_bytes = std::mem::size_of::<W>();
        let bytes = work
            .retained_source_bytes()
            .checked_add(allocation_bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(bytes)?;
        Ok(Self::Deferred { work: Box::new(work), allocation_bytes })
    }

    fn retained_source_bytes(&self) -> usize {
        match self {
            Self::Ready(input) => input.retained_source_bytes(),
            Self::Deferred { work, allocation_bytes } => {
                work.retained_source_bytes().saturating_add(*allocation_bytes)
            }
        }
    }

    // Complete every source recipe through the same original-bank preparation
    // boundary, including the invocation's shared dependency. The initial grant
    // covers frozen work; deferred discovery separately admits its new backing.
    pub(super) fn prepare(
        self,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        admitted: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        if self.retained_source_bytes() > admitted {
            return Err(unavailable(
                "source service returned backing without prior admission",
            ));
        }
        match self {
            Self::Ready(input) => Ok(input),
            Self::Deferred { work, allocation_bytes } => {
                let held_bytes = work
                    .retained_source_bytes()
                    .checked_add(allocation_bytes)
                    .and_then(|bytes| held_bytes.checked_add(bytes))
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                let mut context = EffectProcessorInputPreparationContext {
                    resources,
                    held_bytes,
                    admitted_source_bytes: 0,
                };
                context.admit(0)?;
                let result = work.prepare(&mut context, control);
                input_checkpoint(control)?;
                let input = result?;
                if input.retained_source_bytes() > context.admitted_source_bytes {
                    return Err(unavailable(
                        "deferred preparation returned backing without prior admission",
                    ));
                }
                Ok(input)
            }
        }
    }
}

/// Borrowed by one execution Control. The immutable factory never owns this.
/// Preparation uses the original source scheduler and must obtain `admit` for
/// the complete simultaneous source backing before allocation/materialization.
/// It returns prepared work and frozen sources only: upstream DSP runs after
/// this mutable borrow is restored, allowing nested use of the same service.
pub trait EffectProcessorInputService {
    /// Select only the supplied compiler-proven Definition input; do not infer
    /// a prefix from EffectId, dense stage ordinal or the current pixel buffer.
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError>;

    /// Freeze this compiler-proven Source recipe before borrowing the original
    /// bank for producer metadata or pixels. Ready-only services keep their
    /// existing preparation; deferred work runs after the service loan returns.
    fn prepare_input_plan(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.prepare_input(stage, request, admit, control).map(Into::into)
    }

    /// Resolve one slot of the supplied immutable host layout. Implementations
    /// validate its exact compiler origin and original owner before source I/O.
    /// A legacy Clip-only service refuses; it never substitutes its one Source.
    fn prepare_named_input(
        &mut self,
        _binding: &EffectProcessorNamedInputBinding,
        _slot: u16,
        _request: EffectProcessorInputRequest,
        _admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        Err(unavailable("source service has no named input binding"))
    }

    /// Freeze named preparation while this service is loaned out. Override when
    /// discovering the producer's metadata needs resources from the original
    /// bank. Existing ready services keep their unchanged preparation path.
    fn prepare_named_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.prepare_named_input(binding, slot, request, admit, control).map(Into::into)
    }

    /// Freeze the selected complete image on a shared-value miss. DSP follows
    /// restoration of the original source-service loan.
    fn prepare_shared_input(
        &mut self,
        _binding: &EffectProcessorNamedInputBinding,
        _source: EffectProcessorSharedInput,
        _request: EffectProcessorInputRequest,
        _admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        Err(unavailable("source service has no shared input recipe"))
    }

    /// Freeze the selected complete image when discovery needs the original
    /// bank after loan restoration.
    fn prepare_shared_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.prepare_shared_input(binding, source, request, admit, control)
            .map(Into::into)
    }
}

// A stack-only forwarding loan preserves the original trait object's lifetime
// when another invocation capability is installed for a shorter scope.
struct ForwardInputService<'borrow, 'service>(
    &'borrow mut Option<&'service mut dyn EffectProcessorInputService>,
);

impl EffectProcessorInputService for ForwardInputService<'_, '_> {
    fn prepare_input_plan(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.0
            .as_mut()
            .expect("forwarded installed input service")
            .prepare_input_plan(stage, request, admit, control)
    }
    fn prepare_named_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.0
            .as_mut()
            .expect("forwarded installed input service")
            .prepare_named_input_plan(binding, slot, request, admit, control)
    }
    fn prepare_shared_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.0
            .as_mut()
            .expect("forwarded installed input service")
            .prepare_shared_input_plan(binding, source, request, admit, control)
    }
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.0
            .as_mut()
            .expect("forwarded installed input service")
            .prepare_input(stage, request, admit, control)
    }

    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        self.0
            .as_mut()
            .expect("forwarded installed input service")
            .prepare_named_input(binding, slot, request, admit, control)
    }
}

fn unavailable(reason: &str) -> EffectTemporalExecutionError {
    crate::EffectExecutionError::InputUnavailable { reason: reason.to_owned() }.into()
}

#[derive(Clone)]
pub(super) struct InputScope<'a> {
    pub(super) owner: Arc<dyn std::any::Any + Send + Sync>,
    raster: Option<crate::EffectFloatFrameView<'a>>,
}

impl<'a> EffectProcessorControl<'a> {
    /// Select one graph's immutable host source scope on this same invocation.
    /// A scope is semantic data, never a Session, decoder, callback or author
    /// store. The original service validates its type, compiler provenance and
    /// owning attempt; an unknown scope must not select another source silently.
    /// Cloning an existing Arc creates no additional payload allocation.
    pub fn with_input_scope<S: std::any::Any + Send + Sync, T>(
        &mut self,
        scope: Arc<S>,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let owner: Arc<dyn std::any::Any + Send + Sync> = scope;
        let raster = self
            .input_scope
            .as_ref()
            .filter(|current| Arc::ptr_eq(&owner, &current.owner))
            .and_then(|current| current.raster);
        let previous = self.input_scope.replace(InputScope { owner, raster });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        // Restore before releasing the temporary payload, including a host
        // payload whose destructor unwinds.
        let scoped = std::mem::replace(&mut self.input_scope, previous);
        drop(scoped);
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Read only the installed service's expected scope type. Absence and an
    /// unknown type are distinct: services use has_input_scope to refuse the latter.
    pub fn input_scope<S: std::any::Any + Send + Sync>(&self) -> Option<Arc<S>> {
        self.input_scope.as_ref()?.owner.clone().downcast().ok()
    }

    /// The current owned pass's input raster is borrowable only by its exact
    /// semantic scope. Prepared work may reborrow it during this invocation.
    pub fn input_scope_raster<S: std::any::Any + Send + Sync>(
        &self,
        owner: &Arc<S>,
    ) -> Option<crate::EffectFloatFrameView<'a>> {
        let current = self.input_scope.as_ref()?;
        let active = current.owner.downcast_ref::<S>()?;
        std::ptr::eq(active, owner.as_ref()).then_some(current.raster).flatten()
    }

    pub(crate) fn with_pass_input<T>(
        &mut self,
        raster: crate::EffectFloatFrameView<'_>,
        run: impl FnOnce(&mut EffectProcessorControl<'_>) -> T,
    ) -> T {
        let Some(scope) = &self.input_scope else {
            return run(self);
        };
        let scope = InputScope { owner: scope.owner.clone(), raster: Some(raster) };
        self.with_borrowed_capabilities(None, None, None, Some(scope), run)
    }

    pub fn has_input_scope(&self) -> bool {
        self.input_scope.is_some()
    }

    /// Borrow the original task's source service for this execution only.
    /// Unknown dynamic dependencies bypass scalar pixel output caching. The
    /// consumer must also forbid outer frame reuse without complete source
    /// dependency identity (the installed OFX adapter is already Uncacheable).
    pub fn with_input_service(mut self, service: &'a mut dyn EffectProcessorInputService) -> Self {
        self.input_service = Some(service);
        self
    }

    /// Reborrow this task for one graph's shorter-lived input service.
    ///
    /// The checkpoint, sticky stop and feedback ledger remain the same task's
    /// authority. Contextual occurrence/stage, observation and outer service are
    /// restored even on unwind; no factory retains the borrowed service.
    pub fn with_borrowed_input_service<T>(
        &mut self,
        service: &mut dyn EffectProcessorInputService,
        run: impl FnOnce(&mut EffectProcessorControl<'_>) -> T,
    ) -> T {
        self.with_borrowed_capabilities(Some(service), None, None, None, run)
    }

    /// Loan this invocation's RGB-domain converter to nested upstream execution.
    /// The callback uses the compiled graphs' working-space/configuration
    /// context; a different context must install its own scoped converter.
    /// No processor/cache is created. The original source service, callback,
    /// context and ledger are preserved on return or unwind.
    pub fn with_borrowed_domain_processor<T>(
        &mut self,
        processor: &mut crate::EffectDomainProcessor<'_>,
        run: impl FnOnce(&mut EffectProcessorControl<'_>) -> T,
    ) -> T {
        self.with_borrowed_capabilities(None, Some(processor), None, None, run)
    }

    pub(super) fn with_borrowed_capabilities<T>(
        &mut self,
        source: Option<&mut dyn EffectProcessorInputService>,
        processor: Option<&mut crate::execution::EffectDomainProcessor<'_>>,
        named_call: Option<&ActiveNamedCall<'_>>,
        scope: Option<InputScope<'_>>,
        run: impl FnOnce(&mut EffectProcessorControl<'_>) -> T,
    ) -> T {
        // Exhaustive destructuring keeps future Control state from silently
        // disappearing when this exclusive reborrow crosses a lifetime boundary.
        let EffectProcessorControl {
            checkpoint,
            stopped,
            feedback,
            planned_feedback_bytes,
            observation,
            start_deadline,
            current_occurrence,
            input_service,
            input_binding,
            active_named_call,
            input_scope,
            domain_processor,
            interactive_preview,
            native_viewer_owner,
            gpu_frontier_admission,
            sequential_scope,
            retire_completed_sequence_off_thread,
            processor_parallelism,
        } = self;
        // Forward the original callback rather than shortening a mutable trait
        // object's invariant lifetime or extending the service loan unsafely.
        let mut forward_checkpoint = || checkpoint.as_mut().and_then(|check| check());
        let has_source = input_service.is_some();
        let mut forward_source = ForwardInputService(input_service);
        let input_service: Option<&mut dyn EffectProcessorInputService> = match source {
            Some(source) => Some(source),
            None if has_source => Some(&mut forward_source),
            None => None,
        };
        let has_domain = domain_processor.is_some();
        let mut forward_domain = |pixels: &mut [[f32; 4]], transition| {
            domain_processor.as_mut().expect("forwarded installed domain processor")(
                pixels, transition,
            )
        };
        let domain_processor: Option<&mut crate::execution::EffectDomainProcessor<'_>> =
            match processor {
                Some(processor) => Some(processor),
                None if has_domain => Some(&mut forward_domain),
                None => None,
            };
        let mut borrowed = EffectProcessorControl {
            checkpoint: Some(&mut forward_checkpoint),
            stopped: *stopped,
            feedback: std::mem::take(feedback),
            planned_feedback_bytes: *planned_feedback_bytes,
            observation: observation.clone(),
            start_deadline: *start_deadline,
            current_occurrence: *current_occurrence,
            input_service,
            input_binding: input_binding.clone(),
            active_named_call: named_call.or(*active_named_call),
            input_scope: scope.or_else(|| input_scope.clone()),
            domain_processor,
            interactive_preview: *interactive_preview,
            native_viewer_owner: *native_viewer_owner,
            gpu_frontier_admission: gpu_frontier_admission.clone(),
            sequential_scope: sequential_scope.clone(),
            // Installing a graph's Source service can wrap the current
            // render itself. Input calls are identified by the input scope.
            retire_completed_sequence_off_thread: *retire_completed_sequence_off_thread,
            processor_parallelism: *processor_parallelism,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut borrowed)));
        *stopped = borrowed.stopped;
        *feedback = std::mem::take(&mut borrowed.feedback);
        *planned_feedback_bytes = borrowed.planned_feedback_bytes;
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    pub(crate) fn resolves_domain_processor(&self) -> bool {
        self.domain_processor.is_some()
    }

    pub(crate) fn process_domain_transition(
        &mut self,
        pixels: &mut [[f32; 4]],
        transition: crate::EffectDomainTransition,
    ) -> Option<std::result::Result<(), String>> {
        let processor = self.domain_processor.take()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            processor(pixels, transition)
        }));
        self.domain_processor = Some(processor);
        Some(match result {
            Ok(result) => result,
            // This callback belongs to the host's color runtime. Its panic
            // must not escape into a waiting provider's fault/quarantine guard.
            Err(_) => Err("RGB-domain processor panicked".into()),
        })
    }

    /// Only the executor's current direct-input node may request its Source.
    pub fn resolves_processor_input(&self) -> bool {
        self.input_service.is_some()
            && matches!(
                self.input_binding,
                Some(ProcessorInputBinding::Definition(_))
            )
            && self.current_occurrence.is_some()
    }

    pub(crate) fn uses_input_service(&self) -> bool {
        self.input_service.is_some()
    }

    pub(crate) fn input_stage_for(
        &self,
        graph: &crate::CompiledEffectGraph,
        node: crate::EffectGraphNodeId,
    ) -> Option<crate::graph::ProcessorInputStage> {
        self.input_service.as_ref()?;
        graph.pin_processor_input_stage(node)
    }

    pub(crate) fn with_input_stage<T>(
        &mut self,
        stage: Option<crate::graph::ProcessorInputStage>,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        if self.input_service.is_none() && self.input_binding.is_none() {
            return run(self);
        }
        let previous = std::mem::replace(
            &mut self.input_binding,
            stage.map(ProcessorInputBinding::Definition),
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.input_binding = previous;
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    fn with_input_deadline<T>(
        &mut self,
        deadline: std::time::Instant,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = self.observation.deadline;
        self.observation.deadline = Some(previous.map_or(deadline, |owner| owner.min(deadline)));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.observation.deadline = previous;
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    pub(super) fn prepare_processor_input(
        &mut self,
        selection: ProcessorInputSelection,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> std::result::Result<(), EffectTemporalExecutionError>,
    ) -> std::result::Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        input_checkpoint(self)?;
        if self.current_occurrence.is_none() {
            return Err(unavailable("input request has no active bank occurrence"));
        }
        let binding = self
            .input_binding
            .clone()
            .ok_or_else(|| unavailable("node has no compiled input binding"))?;
        match (&binding, selection) {
            (ProcessorInputBinding::Definition(_), ProcessorInputSelection::Definition) => {}
            (ProcessorInputBinding::Named(binding), ProcessorInputSelection::Named(slot))
                if self
                    .current_occurrence
                    .is_some_and(|(request, _)| binding.admits(request, slot)) => {}
            (ProcessorInputBinding::Named(binding), ProcessorInputSelection::Shared(source))
                if self.current_occurrence.is_some_and(|(request, _)| match source {
                    EffectProcessorSharedInput::Common => binding.admits_call(request),
                    EffectProcessorSharedInput::Slot(slot) => binding.admits(request, slot),
                }) => {}
            _ => {
                return Err(unavailable(
                    "input slot, role or occurrence does not match its compiled binding",
                ))
            }
        }
        let service = self
            .input_service
            .take()
            .ok_or_else(|| unavailable("no invocation input service is bound"))?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match (binding, selection) {
                (ProcessorInputBinding::Definition(stage), ProcessorInputSelection::Definition) => {
                    service.prepare_input_plan(stage.binding(), request, admit, self)
                }
                (ProcessorInputBinding::Named(binding), ProcessorInputSelection::Named(slot)) => {
                    service.prepare_named_input_plan(&binding, slot, request, admit, self)
                }
                (
                    ProcessorInputBinding::Named(binding),
                    ProcessorInputSelection::Shared(source),
                ) => service.prepare_shared_input_plan(&binding, source, request, admit, self),
                _ => unreachable!("validated immutable input selection"),
            }
        }));
        self.input_service = Some(service);
        // Host source callback failures belong to the input, not the waiting
        // provider. Always restore the borrow, including panic and owner stop.
        input_checkpoint(self)?;
        match result {
            Ok(result) => result,
            Err(_) => Err(unavailable("input source service panicked")),
        }
    }
}

fn input_checkpoint(
    control: &mut EffectProcessorControl<'_>,
) -> std::result::Result<(), EffectTemporalExecutionError> {
    control.check().map_err(|_| {
        crate::EffectExecutionError::CustomProcessorStopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        }
        .into()
    })
}

impl EffectProcessorResources<'_> {
    /// Prepare through the original task's borrowed source service, then run
    /// upstream on this invocation's bank/Control. `held_bytes` is the complete
    /// still-live extra parent/native backing, not an increment.
    /// `Absent` is proven absence, never a source failure or an empty pixel ROI.
    pub fn resolve_input_f32(
        &mut self,
        request: EffectProcessorInputRequest,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<ResolvedEffectProcessorInput, EffectTemporalExecutionError> {
        self.resolve_selected_input_f32(
            ProcessorInputSelection::Definition,
            request,
            held_bytes,
            control,
        )
    }

    /// Resolve a compiler-assigned named slot through the same source-service
    /// loan, resource ledger, work executor and publication validation.
    pub fn resolve_named_input_f32(
        &mut self,
        slot: u16,
        request: EffectProcessorInputRequest,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<ResolvedEffectProcessorInput, EffectTemporalExecutionError> {
        self.resolve_selected_input_f32(
            ProcessorInputSelection::Named(slot),
            request,
            held_bytes,
            control,
        )
    }

    fn resolve_selected_input_f32(
        &mut self,
        selection: ProcessorInputSelection,
        request: EffectProcessorInputRequest,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<ResolvedEffectProcessorInput, EffectTemporalExecutionError> {
        control.with_input_deadline(request.deadline, |control| {
            // Metadata callbacks and work destruction belong to the same host
            // input boundary as execution; none may fault the waiting provider.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.resolve_input_scoped(selection, request, held_bytes, control)
            }))
            .map_err(|_| unavailable("upstream input preparation/execution panicked"))?
        })
    }

    fn resolve_input_scoped(
        &mut self,
        selection: ProcessorInputSelection,
        request: EffectProcessorInputRequest,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<ResolvedEffectProcessorInput, EffectTemporalExecutionError> {
        input_checkpoint(control)?;
        request.region.validate()?;
        self.acquire_transient(held_bytes).map_err(|e| {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: e.required_bytes,
                budget_bytes: e.available_bytes,
            }
        })?;
        let mut admitted = 0;
        let mut admit = |bytes: usize| {
            let required_bytes = held_bytes
                .checked_add(bytes)
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
            self.acquire_transient(required_bytes).map_err(|e| {
                EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: e.required_bytes,
                    budget_bytes: e.available_bytes,
                }
            })?;
            admitted = admitted.max(bytes);
            Ok(())
        };
        let preparation = control.prepare_processor_input(selection, request, &mut admit)?;
        let prepared = preparation.prepare(self, held_bytes, admitted, control)?;
        // Source geometry may vary with time. The returned admitted image owns
        // its actual extent/sampling; it cannot exchange the requested instant.
        let image = prepared.image();
        let representation = match &prepared {
            PreparedEffectProcessorInput::Absent { representation, .. } => *representation,
            _ => image.map(|image| (image.format, image.sampling)),
        };
        if let Some((format, _)) = representation {
            if format.precision() != crate::EffectWorkingPrecision::Float32 {
                return Err(unavailable("input did not select Float32 representation"));
            }
            if let ProcessorInputSelection::Named(_) = selection {
                let Some(ProcessorInputBinding::Named(binding)) = &control.input_binding else {
                    return Err(unavailable("named input lost its original binding"));
                };
                if !binding.alpha_formats().contains(format.alpha()) {
                    return Err(unavailable(
                        "named input alpha is outside the provider's declared input formats",
                    ));
                }
                if format.domain() != request.format.domain() {
                    return Err(unavailable(
                        "named input needs an explicit conversion to the requested domain",
                    ));
                }
            }
        }
        let Some(image) = image else {
            let PreparedEffectProcessorInput::Absent { time, representation } = prepared else {
                unreachable!("only explicit absence has no prepared image")
            };
            if time != request.time {
                return Err(unavailable("input absence belongs to a different request"));
            }
            input_checkpoint(control)?;
            return Ok(ResolvedEffectProcessorInput::Absent { representation });
        };
        if image.time != request.time {
            return Err(unavailable("input service returned a different request"));
        }
        let extent = image.extent;
        let origin = image.origin;
        if image.roi != request.region.pixel_roi(extent, origin)? {
            return Err(unavailable(
                "input service returned a different image region",
            ));
        }
        if i32::try_from(extent.width())
            .ok()
            .and_then(|w| origin[0].checked_add(w))
            .is_none()
            || i32::try_from(extent.height())
                .ok()
                .and_then(|h| origin[1].checked_add(h))
                .is_none()
        {
            return Err(unavailable("source image bounds overflow"));
        }
        if let EffectProcessorInputSupport::Producer(support) = image.support {
            let raster = (!support.is_empty()).then_some((extent, origin));
            crate::EffectFloatImageLayout::new(raster, image.format, image.sampling)
                .map_err(|_| unavailable("invalid producer source allocation"))?
                .with_support(support)
                .map_err(|_| unavailable("producer source support is outside its allocation"))?;
            if support.is_empty() && (extent.width() != 0 && extent.height() != 0) {
                return Err(unavailable(
                    "empty producer source retains a raster allocation",
                ));
            }
        }
        let output = prepared.execute(self, held_bytes, control)?;
        input_checkpoint(control)?;
        if output.time() != image.time
            || output.frame_extent() != image.extent
            || output.sampling() != image.sampling
            || output.roi() != image.roi
            || output.format() != image.format
        {
            return Err(unavailable(
                "input execution returned a different image contract",
            ));
        }
        // The returned backing survives the prepared work. Keep publication in
        // the same ledger even for a host work implementation that misreports it.
        let published = held_bytes
            .checked_add(output.retained_bytes())
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        self.acquire_transient(published).map_err(|refusal| {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        Ok(ResolvedEffectProcessorInput::Image { tile: output, origin, support: image.support })
    }
}
