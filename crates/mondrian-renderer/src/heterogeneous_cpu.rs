//! Renderer-owned atomic CPU-prefix preparation for heterogeneous Effects.
//!
//! Scheduling, freshness, deadlines, and presentation remain outside this
//! Module. A caller first prepares the exact CPU-F32 → GPU-F32 graph route,
//! then binds typed working frames under an immutable resource grant. The
//! executor performs no route selection: it executes an all-or-nothing batch
//! and returns move-only completions for
//! [`crate::record_heterogeneous_gpu_continuation`].

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use mondrian_core::{Color, WorkingColorSpace};
use mondrian_effects::{
    CompiledEffectGraph, EffectExecutionSessionConfig, EffectFrameExtent,
    EffectGraphExecutionBudget, HeterogeneousCpuExecutionStopReason,
    HeterogeneousEffectShapeIdentity, PreparedHeterogeneousCpuCompletion,
    PreparedHeterogeneousEffectWork, PreparedHeterogeneousEffectWorkError,
};

use crate::{
    ColorFrameAlpha, ColorFrameDomain, ColorFrameEncoding, ColorFrameResidency, ColorFrameSpace,
    CpuColorFrame, HeterogeneousGpuContinuationError, HeterogeneousGpuExecutionCapability,
    HeterogeneousGpuRecordingRequirements, HeterogeneousGpuResourceGrant, TimelineCompositeScratch,
};

/// Exact immutable CPU-F32 → GPU-F32 route prepared before source pixels are
/// materialized.
///
/// The route owns the graph-value plan and lowered GPU suffix. Once admitted
/// against an actual source extent, a batch cannot change any of those bindings.
#[derive(Debug, Clone)]
pub struct PreparedHeterogeneousEffectRoute {
    graph: Arc<CompiledEffectGraph>,
    work: Arc<PreparedHeterogeneousEffectWork>,
    graph_fingerprint: [u8; 32],
    budget: EffectGraphExecutionBudget,
    gpu_recording_requirements: HeterogeneousGpuRecordingRequirements,
    clip_input: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
}

impl PreparedHeterogeneousEffectRoute {
    /// Prepare the renderer's production heterogeneous route for one exact
    /// graph, extent, and graph-planning budget.
    pub fn prepare(
        graph: Arc<CompiledEffectGraph>,
        extent: EffectFrameExtent,
        budget: EffectGraphExecutionBudget,
    ) -> Result<Self, PreparedHeterogeneousEffectWorkError> {
        let graph_fingerprint = graph.semantic_fingerprint();
        let retained_graph = Arc::clone(&graph);
        let capability = HeterogeneousGpuExecutionCapability::scene_linear_f32().map_err(|_| {
            PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                reason: "renderer_heterogeneous_capability_unavailable",
            }
        })?;
        let work = PreparedHeterogeneousEffectWork::prepare(
            graph,
            capability.environment(),
            capability.request(extent, budget),
        )?;
        let gpu_recording_requirements =
            HeterogeneousGpuRecordingRequirements::from_prepared(work.plan(), work.gpu_suffix())
                .map_err(
                    |_| PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                        reason: "renderer_gpu_recording_requirements_invalid",
                    },
                )?;
        Ok(Self {
            graph: retained_graph,
            work: Arc::new(work),
            graph_fingerprint,
            budget,
            gpu_recording_requirements,
            clip_input: None,
        })
    }

    /// Complete semantic fingerprint of the compiled graph.
    pub fn graph_fingerprint(&self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Exact frame extent used by graph-value planning.
    pub fn frame_extent(&self) -> EffectFrameExtent {
        self.work.plan().frame_extent()
    }

    /// Bind an already selected route to the decoded source's physical extent.
    /// Preview canvas scale and decoder representation need not match.
    pub fn bind_source_extent(
        self,
        extent: EffectFrameExtent,
    ) -> Result<Self, PreparedHeterogeneousEffectWorkError> {
        if self.frame_extent() == extent {
            return Ok(self);
        }
        let mut rebound = Self::prepare(Arc::clone(&self.graph), extent, self.budget)?;
        if rebound.shape_identity() != self.shape_identity() {
            return Err(
                PreparedHeterogeneousEffectWorkError::UnsupportedRouteShape {
                    reason: "source_extent_changed_heterogeneous_route_shape",
                },
            );
        }
        rebound.clip_input = self.clip_input;
        Ok(rebound)
    }

    /// Exact compiled graph whose route was prepared.
    pub fn graph(&self) -> &Arc<CompiledEffectGraph> {
        &self.graph
    }

    /// Effect-owned prepared graph-value work used by CPU and GPU executors.
    pub fn prepared_work(&self) -> &PreparedHeterogeneousEffectWork {
        &self.work
    }

    /// Effects-owned executable route-shape identity.
    pub fn shape_identity(&self) -> HeterogeneousEffectShapeIdentity {
        self.work.shape_identity()
    }

    /// Exact logical bytes retained by all successful CPU frontier values.
    pub fn cpu_frontier_retained_bytes(&self) -> u64 {
        self.work.cpu_frontier_retained_bytes()
    }

    /// Exact peak host residency proved by graph-value planning.
    pub fn graph_peak_host_bytes(&self) -> u64 {
        self.work.plan().peak_host_bytes()
    }

    /// Exact peak device residency proved by graph-value planning.
    pub fn graph_peak_device_bytes(&self) -> u64 {
        self.work.plan().peak_device_bytes()
    }

    /// Exact aggregate transfer bytes proved by graph-value planning.
    pub fn graph_transfer_bytes(&self) -> u64 {
        self.work.plan().transfer_bytes()
    }

    /// Exact transient scalar bytes required by the CPU prefix.
    pub fn cpu_required_working_bytes(&self) -> usize {
        self.work.cpu_required_working_bytes()
    }

    /// Exact graph-planning authority used during preparation.
    pub const fn graph_budget(&self) -> EffectGraphExecutionBudget {
        self.budget
    }

    /// wgpu upload and physical recording residency known before CPU work.
    pub const fn gpu_recording_requirements(&self) -> HeterogeneousGpuRecordingRequirements {
        self.gpu_recording_requirements
    }

    /// Original Clip semantics carried into the route's actual execution.
    pub fn clip_input_plan(&self) -> Option<&Arc<crate::PreparedTimelineClipInputPlan>> {
        self.clip_input.as_ref()
    }

    /// Bind a plan prepared for this placement and originating frame request.
    /// Actual job authority is lent only while executing the CPU prefix; input
    /// stages still validate against the plan's original program.
    pub fn bind_clip_input(&mut self, plan: Arc<crate::PreparedTimelineClipInputPlan>) {
        self.clip_input = Some(plan);
    }

    fn work(&self) -> &PreparedHeterogeneousEffectWork {
        self.prepared_work()
    }

    fn budget(&self) -> EffectGraphExecutionBudget {
        self.graph_budget()
    }
}

/// One immutable source for a heterogeneous CPU prefix.
///
/// Decoded, titled, and nested sources bind an already-owned working frame.
/// Procedural Solid Color sources retain only their exact extent and authored
/// color until the validated executor begins, so planning never allocates a
/// full raster merely to discover that the batch grant is insufficient.
#[derive(Debug, Clone)]
pub enum HeterogeneousCpuPrefixSource {
    /// Existing CPU-resident working-linear pixels.
    WorkingFrame(CpuColorFrame),
    /// Procedural working-linear Solid Color generated under execution
    /// authority.
    SolidColor {
        /// Exact raster frozen by route preparation.
        extent: EffectFrameExtent,
        /// Explicit sampling of this procedural raster.
        sampling: mondrian_core::ImageSampling,
        /// Straight-alpha authored working-domain color.
        color: Color,
    },
}

impl HeterogeneousCpuPrefixSource {
    /// Bind an existing typed working frame.
    pub fn working_frame(frame: CpuColorFrame) -> Self {
        Self::WorkingFrame(frame)
    }

    /// Bind a procedural Solid Color without allocating its raster.
    pub const fn solid_color(
        extent: EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
        color: Color,
    ) -> Self {
        Self::SolidColor { extent, sampling, color }
    }

    fn extent(&self) -> EffectFrameExtent {
        match self {
            Self::WorkingFrame(frame) => {
                let descriptor = frame.descriptor();
                EffectFrameExtent::new(descriptor.width, descriptor.height)
            }
            Self::SolidColor { extent, .. } => *extent,
        }
    }
}

#[derive(Debug, Clone)]
enum BatchSource {
    Ready(HeterogeneousCpuPrefixSource),
    Prepared(crate::CachedPreparedSourceFrame),
}

/// One source to be evaluated as working-linear pixels in an atomic CPU batch.
#[derive(Debug, Clone)]
pub struct HeterogeneousCpuPrefixBatchItem {
    address: u32,
    route: PreparedHeterogeneousEffectRoute,
    source: BatchSource,
    working_color_space: WorkingColorSpace,
    frame_seed: i64,
}

impl HeterogeneousCpuPrefixBatchItem {
    /// Bind one compiled graph to an exact working frame and deterministic
    /// frame seed.
    pub fn new(
        address: u32,
        route: PreparedHeterogeneousEffectRoute,
        input: CpuColorFrame,
        working_color_space: WorkingColorSpace,
        frame_seed: i64,
    ) -> Self {
        Self {
            address,
            route,
            source: BatchSource::Ready(HeterogeneousCpuPrefixSource::working_frame(input)),
            working_color_space,
            frame_seed,
        }
    }

    /// Bind decoded pixels and their exact input transform for worker-side conversion.
    pub fn new_prepared_source(
        address: u32,
        route: PreparedHeterogeneousEffectRoute,
        source: crate::CachedPreparedSourceFrame,
        working_color_space: WorkingColorSpace,
        frame_seed: i64,
    ) -> Self {
        Self {
            address,
            route,
            source: BatchSource::Prepared(source),
            working_color_space,
            frame_seed,
        }
    }

    /// Bind one compiled graph to a procedural Solid Color source whose raster
    /// will be allocated only after the complete batch validates.
    pub fn new_solid_color(
        address: u32,
        route: PreparedHeterogeneousEffectRoute,
        sampling: mondrian_core::ImageSampling,
        color: Color,
        working_color_space: WorkingColorSpace,
        frame_seed: i64,
    ) -> Self {
        let extent = route.frame_extent();
        Self {
            address,
            route,
            source: BatchSource::Ready(HeterogeneousCpuPrefixSource::solid_color(
                extent, sampling, color,
            )),
            working_color_space,
            frame_seed,
        }
    }

    /// Caller-owned address retained in the completion.
    pub const fn address(&self) -> u32 {
        self.address
    }

    /// Complete compiled-graph semantic fingerprint.
    pub fn graph_fingerprint(&self) -> [u8; 32] {
        self.route.graph_fingerprint()
    }

    /// Declared working-space identity.
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        self.working_color_space
    }

    /// Deterministic frame seed.
    pub const fn frame_seed(&self) -> i64 {
        self.frame_seed
    }

    /// Known raster extent, including sources whose materialization is deferred.
    pub fn frame_extent(&self) -> EffectFrameExtent {
        match &self.source {
            BatchSource::Ready(source) => source.extent(),
            BatchSource::Prepared(source) => {
                let (width, height) = source.source().extent();
                EffectFrameExtent::new(width, height)
            }
        }
    }
}

/// Frozen renderer authority for one atomic CPU-prefix batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeterogeneousCpuPrefixBatchGrant {
    effect_session: EffectExecutionSessionConfig,
    graph_execution: EffectGraphExecutionBudget,
    max_batch_items: usize,
    max_batch_retained_bytes: u64,
}

impl HeterogeneousCpuPrefixBatchGrant {
    /// Construct exact Session, graph-planning, cardinality, and retained-value
    /// limits.
    pub const fn new(
        effect_session: EffectExecutionSessionConfig,
        graph_execution: EffectGraphExecutionBudget,
        max_batch_items: usize,
        max_batch_retained_bytes: u64,
    ) -> Self {
        Self {
            effect_session,
            graph_execution,
            max_batch_items,
            max_batch_retained_bytes,
        }
    }

    /// Effect Session cache and transient working-set authority.
    pub const fn effect_session(self) -> EffectExecutionSessionConfig {
        self.effect_session
    }

    /// Frame-local graph-value planning authority.
    pub const fn graph_execution(self) -> EffectGraphExecutionBudget {
        self.graph_execution
    }

    /// Maximum number of addressed items.
    pub const fn max_batch_items(self) -> usize {
        self.max_batch_items
    }

    /// Maximum aggregate logical bytes retained by immutable inputs plus all
    /// successful CPU frontier values.
    pub const fn max_batch_retained_bytes(self) -> u64 {
        self.max_batch_retained_bytes
    }
}

/// Immutable, all-or-nothing heterogeneous CPU-prefix request.
#[derive(Debug, Clone)]
pub struct HeterogeneousCpuPrefixBatchRequest {
    grant: HeterogeneousCpuPrefixBatchGrant,
    items: Box<[HeterogeneousCpuPrefixBatchItem]>,
    native_frontier: Option<(crate::NativeEffectFrontier, HeterogeneousGpuResourceGrant)>,
}

impl HeterogeneousCpuPrefixBatchRequest {
    /// Construct an atomic batch. Call [`Self::validate`] before scheduling to
    /// reject malformed work without consuming queue capacity.
    pub fn new(
        grant: HeterogeneousCpuPrefixBatchGrant,
        items: impl Into<Box<[HeterogeneousCpuPrefixBatchItem]>>,
    ) -> Self {
        Self { grant, items: items.into(), native_frontier: None }
    }

    /// Offer this batch the actual consumer's device and GPU grant.
    pub fn with_native_frontier(
        mut self,
        device: Option<crate::NativeEffectFrontier>,
        grant: HeterogeneousGpuResourceGrant,
    ) -> Self {
        self.native_frontier = device.map(|device| (device, grant));
        self
    }

    fn native_frontier_headroom(
        &self,
        retained_bytes: u64,
    ) -> Option<(&crate::NativeEffectFrontier, usize)> {
        let (device, grant) = self.native_frontier.as_ref()?;
        let (mut bytes, mut textures, mut frontiers) = (0_u64, 0_u64, 0_u64);
        for item in &self.items {
            let recording = item.route.gpu_recording_requirements();
            bytes = bytes.checked_add(recording.device_bytes())?;
            textures = textures.checked_add(recording.device_materializations())?;
            frontiers = frontiers.checked_add(item.route.work().device_frontier_count() as u64)?;
        }
        if frontiers == 0 || textures.checked_add(frontiers)? > grant.max_device_materializations()
        {
            return None;
        }
        let status_bytes =
            frontiers.checked_mul(crate::heterogeneous_gpu::NATIVE_FRONTIER_STATUS_BYTES)?;
        if status_bytes > grant.max_readback_bytes() {
            return None;
        }
        let available_bytes = grant
            .max_device_bytes()
            .checked_sub(bytes)?
            .checked_sub(status_bytes.checked_mul(2)?)?
            .min(self.grant.max_batch_retained_bytes.checked_sub(retained_bytes)?);
        Some((
            device,
            usize::try_from(available_bytes).unwrap_or(usize::MAX),
        ))
    }

    /// Frozen resource authority.
    pub const fn grant(&self) -> HeterogeneousCpuPrefixBatchGrant {
        self.grant
    }

    /// Inputs in deterministic recording order.
    pub fn items(&self) -> &[HeterogeneousCpuPrefixBatchItem] {
        &self.items
    }

    /// Validate frame contracts, unique addresses, and retained-value
    /// authority without preparing or executing an Effect graph.
    pub fn validate(&self) -> Result<(), HeterogeneousCpuPrefixBatchError> {
        validate_batch_request(self).map(drop)
    }

    /// Validate every route against the GPU authority frozen by the same
    /// admission decision before the atomic CPU batch begins.
    pub fn validate_gpu_recording_grant(
        &self,
        grant: HeterogeneousGpuResourceGrant,
    ) -> Result<(), HeterogeneousGpuContinuationError> {
        for item in &self.items {
            item.route.gpu_recording_requirements().validate(grant)?;
        }
        Ok(())
    }
}

impl HeterogeneousCpuPrefixBatchError {
    pub fn exclusive_instance_wait(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        match self {
            Self::Execute { source, .. } => source.exclusive_instance_wait(),
            _ => None,
        }
    }

    /// The exact processor/occurrence that blocked this attempted batch.
    /// This is not successful frame completion or GPU publication evidence.
    pub fn processor_blocked(
        &self,
    ) -> Option<&std::sync::Arc<mondrian_effects::EffectProcessorFeedbackReceipt>> {
        match self {
            Self::Execute { source, .. } => source.processor_blocked(),
            _ => None,
        }
    }
}

/// One addressed CPU completion awaiting its exact renderer GPU suffix.
#[derive(Debug)]
pub struct HeterogeneousCpuPrefixBatchCompletion {
    address: u32,
    completion: PreparedHeterogeneousCpuCompletion,
}

impl HeterogeneousCpuPrefixBatchCompletion {
    /// Caller-owned address.
    pub const fn address(&self) -> u32 {
        self.address
    }

    /// Exact CPU completion and pending graph-value token chain.
    pub const fn completion(&self) -> &PreparedHeterogeneousCpuCompletion {
        &self.completion
    }

    /// Consume the addressed handoff.
    pub fn into_parts(self) -> (u32, PreparedHeterogeneousCpuCompletion) {
        (self.address, self.completion)
    }
}

/// Successful atomic CPU-prefix batch in input order.
#[derive(Debug)]
pub struct HeterogeneousCpuPrefixBatchOutput {
    completions: Box<[HeterogeneousCpuPrefixBatchCompletion]>,
}

impl HeterogeneousCpuPrefixBatchOutput {
    /// Addressed completions in deterministic request order.
    pub fn completions(&self) -> &[HeterogeneousCpuPrefixBatchCompletion] {
        &self.completions
    }

    /// Move bounded facts out of this admitted batch without copying any raster.
    ///
    /// Observe each source address before merging its receipts. Observations
    /// are provisional until the complete batch fits the feedback budget.
    pub fn take_processor_feedback(
        &mut self,
        mut observe: impl FnMut(u32, &mondrian_effects::EffectProcessorFeedbackBatch),
    ) -> Result<
        mondrian_effects::EffectProcessorFeedbackBatch,
        mondrian_effects::EffectProcessorFeedbackError,
    > {
        let mut feedback = mondrian_effects::EffectProcessorFeedbackBatch::new();
        for item in &mut self.completions {
            let source = item.completion.take_processor_feedback();
            observe(item.address, &source);
            feedback.append(source)?;
        }
        Ok(feedback)
    }

    /// Consume all addressed completions.
    pub fn into_completions(self) -> Box<[HeterogeneousCpuPrefixBatchCompletion]> {
        self.completions
    }
}

/// Why a typed frame cannot enter the working-linear CPU-prefix seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HeterogeneousCpuPrefixFrameContractViolation {
    /// The frame is not a working-domain value.
    #[error("frame domain is {actual:?}, expected Working")]
    Domain {
        /// Rejected domain.
        actual: ColorFrameDomain,
    },
    /// The frame is not linear floating point.
    #[error("frame encoding is {actual:?}, expected LinearFloat")]
    Encoding {
        /// Rejected encoding.
        actual: ColorFrameEncoding,
    },
    /// The frame is not CPU resident.
    #[error("frame residency is {actual:?}, expected Cpu")]
    Residency {
        /// Rejected residency.
        actual: ColorFrameResidency,
    },
    /// The descriptor does not carry the declared working identity.
    #[error("frame color identity is {actual:?}, expected Working({expected:?})")]
    ColorSpace {
        /// Declared identity.
        expected: WorkingColorSpace,
        /// Rejected descriptor identity.
        actual: ColorFrameSpace,
    },
    /// The typed float payload does not carry the declared identity.
    #[error("working pixel identity is {actual:?}, expected {expected:?}")]
    PixelColorSpace {
        /// Declared identity.
        expected: WorkingColorSpace,
        /// Rejected pixel identity.
        actual: WorkingColorSpace,
    },
    /// Premultiplied pixels cannot cross the Effect/color seam.
    #[error("frame alpha association is {actual:?}, expected straight-compatible coverage")]
    Alpha {
        /// Rejected alpha contract.
        actual: ColorFrameAlpha,
    },
    /// Descriptor and typed pixels disagree.
    #[error(
        "frame descriptor/payload mismatch: descriptor {descriptor_width}x{descriptor_height}, \
         payload {payload_width}x{payload_height} with {payload_pixels} pixels"
    )]
    PayloadExtent {
        /// Descriptor width.
        descriptor_width: u32,
        /// Descriptor height.
        descriptor_height: u32,
        /// Pixel payload width.
        payload_width: u32,
        /// Pixel payload height.
        payload_height: u32,
        /// Pixel payload cardinality.
        payload_pixels: usize,
    },
}

/// Request validation, route preparation, or controlled execution failure.
#[derive(Debug, thiserror::Error)]
pub enum HeterogeneousCpuPrefixBatchError {
    /// The submitted source could not produce its exact working raster.
    #[error("CPU batch item {address} input color preparation failed: {source}")]
    InputColor {
        address: u32,
        source: Arc<crate::RenderColorTransformError>,
    },
    /// The prepared Clip cannot borrow an input service for this job.
    #[error("CPU batch item {address} input plan failed: {source}")]
    InputPlan {
        address: u32,
        source: crate::TimelineTemporalPreparationError,
    },
    /// The whole task's existing and prospective feedback cannot be admitted.
    #[error("CPU batch feedback admission failed: {0}")]
    Feedback(mondrian_effects::EffectProcessorFeedbackError),
    /// Declared whole-batch feedback policy refused work before any DSP.
    #[error("CPU batch feedback occurrences {actual} exceed {limit}")]
    FeedbackCapacityExceeded {
        /// Immutable provider-declared occurrence count.
        actual: usize,
        /// Whole batch bounded observer capacity.
        limit: usize,
    },
    /// Atomic batches must contain at least one item.
    #[error("heterogeneous CPU-prefix batch is empty")]
    EmptyBatch,
    /// Batch cardinality exceeds caller authority.
    #[error("heterogeneous CPU-prefix batch contains {actual} items; grant permits {limit}")]
    BatchItemLimitExceeded {
        /// Submitted item count.
        actual: usize,
        /// Granted maximum.
        limit: usize,
    },
    /// Two outputs would claim the same caller address.
    #[error("heterogeneous CPU-prefix batch repeats address {address}")]
    DuplicateAddress {
        /// Ambiguous address.
        address: u32,
    },
    /// One input violates the typed working-frame contract.
    #[error("heterogeneous CPU-prefix item {address} has an invalid frame: {violation}")]
    FrameContract {
        /// Caller address.
        address: u32,
        /// Rejected contract dimension.
        violation: HeterogeneousCpuPrefixFrameContractViolation,
    },
    /// A procedural source carries a non-finite authored color and cannot
    /// create deterministic working pixels.
    #[error("heterogeneous CPU-prefix item {address} has a non-finite Solid Color source")]
    NonFiniteSolidColor {
        /// Caller address.
        address: u32,
    },
    /// The materialized frame no longer matches the pre-decoding route extent.
    #[error(
        "heterogeneous CPU-prefix item {address} extent changed after route preparation: prepared={prepared:?}, actual={actual:?}"
    )]
    PreparedExtentMismatch {
        /// Caller address.
        address: u32,
        /// Extent frozen by route preparation.
        prepared: EffectFrameExtent,
        /// Extent carried by the bound working frame.
        actual: EffectFrameExtent,
    },
    /// A caller attempted to bind work prepared under different graph-planning
    /// authority.
    #[error("heterogeneous CPU-prefix item {address} route budget differs from the batch grant")]
    PreparedBudgetMismatch {
        /// Caller address.
        address: u32,
    },
    /// Aggregate retained-value accounting overflowed.
    #[error("heterogeneous CPU-prefix batch pixel-byte accounting overflowed")]
    BatchPixelBytesOverflow,
    /// Immutable inputs plus successful outputs exceed caller authority.
    #[error(
        "heterogeneous CPU-prefix batch retains {required} pixel bytes; grant permits {limit}"
    )]
    BatchPixelBytesExceeded {
        /// Conservatively retained logical bytes.
        required: u64,
        /// Granted maximum.
        limit: u64,
    },
    /// Cooperative cancellation or deadline stopped the atomic batch.
    #[error("heterogeneous CPU-prefix batch stopped: {reason:?}")]
    Stopped {
        /// Caller-owned stop classification.
        reason: HeterogeneousCpuExecutionStopReason,
    },
    /// Scalar CPU-prefix execution failed.
    #[error("heterogeneous CPU-prefix item {address} execution failed: {source}")]
    Execute {
        /// Caller address.
        address: u32,
        /// Effect-owned reason.
        #[source]
        source: PreparedHeterogeneousEffectWorkError,
    },
}

/// Exclusive renderer execution owner for serial CPU-prefix batches.
///
/// One Preview worker or Export job owns one instance. A panic boundary must
/// replace the complete executor before admitting later work so no mutable
/// Effect Session survives an unwind.
#[derive(Default)]
pub struct HeterogeneousCpuPrefixBatchExecutor {
    scratch: TimelineCompositeScratch,
}

impl HeterogeneousCpuPrefixBatchExecutor {
    /// Loan this worker's existing compositor owner for prepared Timeline work.
    /// The caller must retain the worker's panic boundary; no second Session or
    /// processor bank is created by this loan.
    pub fn with_composite_scratch<T>(
        &mut self,
        run: impl FnOnce(&mut TimelineCompositeScratch) -> T,
    ) -> T {
        run(&mut self.scratch)
    }

    /// Current owner observation; borrowing it cannot replace the bank.
    pub fn processor_observation(&self) -> mondrian_effects::EffectProcessorObservation {
        self.scratch.processor_observation()
    }
    /// Reconcile closed generic native GUIs without executing a graph again.
    pub fn reconcile_processor_guis(&mut self) -> usize {
        self.scratch.reconcile_processor_guis()
    }

    /// Bind the current producer task's exact observer/deadline before execute;
    /// clear it on every terminal disposition, including errors.
    pub fn bind_processor_observation(
        &mut self,
        observation: mondrian_effects::EffectProcessorObservation,
    ) {
        self.scratch.bind_processor_observation(observation);
    }

    /// Execute every item serially and publish completions only if the complete
    /// batch succeeds.
    pub fn execute(
        &mut self,
        request: HeterogeneousCpuPrefixBatchRequest,
        generation: u64,
        mut checkpoint: impl FnMut() -> Option<HeterogeneousCpuExecutionStopReason>,
    ) -> Result<HeterogeneousCpuPrefixBatchOutput, HeterogeneousCpuPrefixBatchError> {
        let mut poll = || checkpoint().map(processor_stop_reason);
        let mut control = mondrian_effects::EffectProcessorControl::new(&mut poll);
        control.bind_observation(self.scratch.processor_observation());
        self.execute_with_control(request, generation, &mut control)
    }

    /// Execute the atomic batch using its actual task's Control. Source loans,
    /// original observations, sticky stop and prior receipts survive every item.
    pub fn execute_with_control(
        &mut self,
        request: HeterogeneousCpuPrefixBatchRequest,
        generation: u64,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<HeterogeneousCpuPrefixBatchOutput, HeterogeneousCpuPrefixBatchError> {
        self.execute_inner(request, generation, control, None)
    }

    /// Bind each original Clip plan to this actual job's authority and source
    /// resolver. The resolver returns admitted source tiles only; the same bank
    /// executes upstream DSP after the mutable service loan is restored.
    pub fn execute_with_timeline_inputs(
        &mut self,
        request: HeterogeneousCpuPrefixBatchRequest,
        inputs: &mut crate::TimelineProcessorInputExecution<'_>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<HeterogeneousCpuPrefixBatchOutput, HeterogeneousCpuPrefixBatchError> {
        self.execute_inner(
            request,
            inputs.authority().generation(),
            control,
            Some(inputs),
        )
    }

    fn execute_inner(
        &mut self,
        request: HeterogeneousCpuPrefixBatchRequest,
        generation: u64,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        mut sources: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
    ) -> Result<HeterogeneousCpuPrefixBatchOutput, HeterogeneousCpuPrefixBatchError> {
        let retained_bytes = validate_batch_request(&request)?;
        let mut frontier = request.native_frontier_headroom(retained_bytes);
        let mut feedback = mondrian_effects::EffectProcessorFeedbackRequirements::default();
        for item in &request.items {
            feedback.merge(
                mondrian_effects::EffectProcessorFeedbackRequirements::for_compiled_graph(
                    item.route.graph(),
                ),
            );
        }
        control
            .admit_feedback_route(feedback)
            .map_err(HeterogeneousCpuPrefixBatchError::Feedback)?;

        stop_controlled(control)?;
        self.scratch.reconfigure_effect_execution(request.grant.effect_session);
        self.scratch.bind_effect_execution_generation(generation);
        let mut completions = Vec::with_capacity(request.items.len());
        for item in &request.items {
            stop_controlled(control)?;
            let source = match &item.source {
                BatchSource::Ready(source) => Cow::Borrowed(source),
                BatchSource::Prepared(source) => {
                    let converted = source
                        .working_frame(self.scratch.color_execution_mut())
                        .map_err(|source| HeterogeneousCpuPrefixBatchError::InputColor {
                            address: item.address,
                            source,
                        })?
                        .frame;
                    stop_controlled(control)?;
                    validate_working_frame(item, &converted)?;
                    Cow::Owned(HeterogeneousCpuPrefixSource::WorkingFrame(converted))
                }
            };
            let current = match source.as_ref() {
                HeterogeneousCpuPrefixSource::WorkingFrame(frame) => Some(frame),
                HeterogeneousCpuPrefixSource::SolidColor { .. } => None,
            };
            let mut execute = |control: &mut mondrian_effects::EffectProcessorControl<'_>| {
                Ok::<_, HeterogeneousCpuPrefixBatchError>(
                    if let Some(inputs) = sources.as_deref_mut()
                        && let Some(plan) = &item.route.clip_input
                    {
                        inputs
                            .with_clip_inputs(
                                plan,
                                current,
                                item.working_color_space,
                                control,
                                |control| {
                                    execute_batch_item(
                                        &mut self.scratch,
                                        item,
                                        &source,
                                        generation,
                                        control,
                                    )
                                },
                            )
                            .map_err(|source| HeterogeneousCpuPrefixBatchError::InputPlan {
                                address: item.address,
                                source,
                            })?
                    } else {
                        execute_batch_item(&mut self.scratch, item, &source, generation, control)
                    },
                )
            };
            let completion_result = match frontier {
                Some((device, bytes)) if bytes != 0 && item.route.work().has_device_frontier() => {
                    control.with_gpu_frontier_admission(
                        device.device(),
                        bytes,
                        device.storage(),
                        execute,
                    )?
                }
                _ => execute(control)?,
            };
            let completion = match completion_result {
                Ok(completion) => completion,
                Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped { reason, .. }) => {
                    return Err(HeterogeneousCpuPrefixBatchError::Stopped { reason });
                }
                Err(source) => {
                    return Err(HeterogeneousCpuPrefixBatchError::Execute {
                        address: item.address,
                        source,
                    });
                }
            };
            stop_controlled(control)?;
            if let Some((_, remaining)) = &mut frontier {
                for frame in
                    completion.boundary_values().iter().filter_map(|value| value.device_frame())
                {
                    *remaining = remaining
                        .checked_sub(frame.retained_bytes())
                        .ok_or(HeterogeneousCpuPrefixBatchError::BatchPixelBytesOverflow)?;
                }
            }
            completions
                .push(HeterogeneousCpuPrefixBatchCompletion { address: item.address, completion });
        }
        Ok(HeterogeneousCpuPrefixBatchOutput { completions: completions.into_boxed_slice() })
    }
}

fn execute_batch_item(
    scratch: &mut TimelineCompositeScratch,
    item: &HeterogeneousCpuPrefixBatchItem,
    source: &HeterogeneousCpuPrefixSource,
    generation: u64,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<PreparedHeterogeneousCpuCompletion, PreparedHeterogeneousEffectWorkError> {
    match source {
        HeterogeneousCpuPrefixSource::WorkingFrame(input) => scratch
            .execute_prepared_heterogeneous_cpu_prefix_with_control(
                item.route.work(),
                generation,
                mondrian_effects::EffectFloatFrameView::new(
                    mondrian_effects::EffectFrameExtent::new(
                        input.rgba_f32().width,
                        input.rgba_f32().height,
                    ),
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        input.rgba_f32().alpha,
                    ),
                    input.rgba_f32().sampling,
                    &input.rgba_f32().data,
                ),
                item.frame_seed,
                item.working_color_space,
                control,
            ),
        HeterogeneousCpuPrefixSource::SolidColor { extent, sampling, color } => scratch
            .execute_prepared_heterogeneous_solid_cpu_prefix_with_control(
                item.route.work(),
                generation,
                *extent,
                *sampling,
                *color,
                item.frame_seed,
                item.working_color_space,
                control,
            ),
    }
}

pub(crate) fn processor_stop_reason(
    reason: HeterogeneousCpuExecutionStopReason,
) -> mondrian_effects::EffectProcessorStopReason {
    match reason {
        HeterogeneousCpuExecutionStopReason::Canceled => {
            mondrian_effects::EffectProcessorStopReason::Canceled
        }
        HeterogeneousCpuExecutionStopReason::DeadlineExpired => {
            mondrian_effects::EffectProcessorStopReason::DeadlineExpired
        }
    }
}

pub(crate) fn heterogeneous_stop_reason(
    reason: mondrian_effects::EffectProcessorStopReason,
) -> HeterogeneousCpuExecutionStopReason {
    match reason {
        mondrian_effects::EffectProcessorStopReason::Canceled
        | mondrian_effects::EffectProcessorStopReason::FrameReplaced => {
            HeterogeneousCpuExecutionStopReason::Canceled
        }
        mondrian_effects::EffectProcessorStopReason::DeadlineExpired => {
            HeterogeneousCpuExecutionStopReason::DeadlineExpired
        }
    }
}

fn stop_controlled(
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<(), HeterogeneousCpuPrefixBatchError> {
    control
        .checkpoint()
        .map_err(|reason| HeterogeneousCpuPrefixBatchError::Stopped {
            reason: heterogeneous_stop_reason(reason),
        })
}

fn validate_batch_request(
    request: &HeterogeneousCpuPrefixBatchRequest,
) -> Result<u64, HeterogeneousCpuPrefixBatchError> {
    if request.items.is_empty() {
        return Err(HeterogeneousCpuPrefixBatchError::EmptyBatch);
    }
    if request.items.len() > request.grant.max_batch_items {
        return Err(HeterogeneousCpuPrefixBatchError::BatchItemLimitExceeded {
            actual: request.items.len(),
            limit: request.grant.max_batch_items,
        });
    }
    let mut addresses = HashSet::with_capacity(request.items.len());
    let mut retained_pixel_bytes = 0_u64;
    let mut feedback_slots = 0usize;
    for item in &request.items {
        feedback_slots = feedback_slots
            .checked_add(item.route.work().cpu_feedback_slots())
            .ok_or(HeterogeneousCpuPrefixBatchError::BatchPixelBytesOverflow)?;
        if feedback_slots > mondrian_effects::EFFECT_PROCESSOR_FEEDBACK_SLOTS {
            return Err(HeterogeneousCpuPrefixBatchError::FeedbackCapacityExceeded {
                actual: feedback_slots,
                limit: mondrian_effects::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
            });
        }
        if !addresses.insert(item.address) {
            return Err(HeterogeneousCpuPrefixBatchError::DuplicateAddress {
                address: item.address,
            });
        }
        match &item.source {
            BatchSource::Ready(HeterogeneousCpuPrefixSource::WorkingFrame(frame)) => {
                validate_working_frame(item, frame)?;
            }
            BatchSource::Prepared(source) => {
                let actual = source.source().working_color_space();
                if actual != item.working_color_space {
                    return Err(HeterogeneousCpuPrefixBatchError::FrameContract {
                        address: item.address,
                        violation: HeterogeneousCpuPrefixFrameContractViolation::ColorSpace {
                            expected: item.working_color_space,
                            actual: ColorFrameSpace::Working(actual),
                        },
                    });
                }
            }
            BatchSource::Ready(HeterogeneousCpuPrefixSource::SolidColor { color, .. }) => {
                if ![color.r, color.g, color.b, color.a].into_iter().all(f32::is_finite) {
                    return Err(HeterogeneousCpuPrefixBatchError::NonFiniteSolidColor {
                        address: item.address,
                    });
                }
            }
        }
        let actual_extent = item.frame_extent();
        if item.route.frame_extent() != actual_extent {
            return Err(HeterogeneousCpuPrefixBatchError::PreparedExtentMismatch {
                address: item.address,
                prepared: item.route.frame_extent(),
                actual: actual_extent,
            });
        }
        if item.route.budget() != request.grant.graph_execution {
            return Err(HeterogeneousCpuPrefixBatchError::PreparedBudgetMismatch {
                address: item.address,
            });
        }
        let frame_bytes = u64::from(actual_extent.width())
            .checked_mul(u64::from(actual_extent.height()))
            .and_then(|pixels| {
                pixels
                    .checked_mul(u64::try_from(std::mem::size_of::<[f32; 4]>()).unwrap_or(u64::MAX))
            })
            .ok_or(HeterogeneousCpuPrefixBatchError::BatchPixelBytesOverflow)?;
        retained_pixel_bytes = retained_pixel_bytes
            .checked_add(frame_bytes)
            .and_then(|bytes| bytes.checked_add(item.route.cpu_frontier_retained_bytes()))
            .ok_or(HeterogeneousCpuPrefixBatchError::BatchPixelBytesOverflow)?;
    }
    if retained_pixel_bytes > request.grant.max_batch_retained_bytes {
        return Err(HeterogeneousCpuPrefixBatchError::BatchPixelBytesExceeded {
            required: retained_pixel_bytes,
            limit: request.grant.max_batch_retained_bytes,
        });
    }
    Ok(retained_pixel_bytes)
}

fn validate_working_frame(
    item: &HeterogeneousCpuPrefixBatchItem,
    input: &CpuColorFrame,
) -> Result<(), HeterogeneousCpuPrefixBatchError> {
    validate_working_frame_contract(item, input).map_err(|violation| {
        HeterogeneousCpuPrefixBatchError::FrameContract { address: item.address, violation }
    })
}

fn validate_working_frame_contract(
    item: &HeterogeneousCpuPrefixBatchItem,
    input: &CpuColorFrame,
) -> Result<(), HeterogeneousCpuPrefixFrameContractViolation> {
    let descriptor = input.descriptor();
    if descriptor.domain != ColorFrameDomain::Working {
        return Err(HeterogeneousCpuPrefixFrameContractViolation::Domain {
            actual: descriptor.domain,
        });
    }
    if descriptor.encoding != ColorFrameEncoding::LinearFloat {
        return Err(HeterogeneousCpuPrefixFrameContractViolation::Encoding {
            actual: descriptor.encoding,
        });
    }
    if descriptor.residency != ColorFrameResidency::Cpu {
        return Err(HeterogeneousCpuPrefixFrameContractViolation::Residency {
            actual: descriptor.residency,
        });
    }
    if descriptor.color_space != ColorFrameSpace::Working(item.working_color_space) {
        return Err(HeterogeneousCpuPrefixFrameContractViolation::ColorSpace {
            expected: item.working_color_space,
            actual: descriptor.color_space,
        });
    }
    let frame = input.rgba_f32();
    if frame.color_space != item.working_color_space {
        return Err(
            HeterogeneousCpuPrefixFrameContractViolation::PixelColorSpace {
                expected: item.working_color_space,
                actual: frame.color_space,
            },
        );
    }
    let source_contract = item
        .route
        .work()
        .plan()
        .materialization(item.route.work().plan().input_materialization())
        .map(|value| value.residency().format());
    if !source_contract.is_some_and(|format| format.alpha().formats().contains(descriptor.alpha)) {
        return Err(HeterogeneousCpuPrefixFrameContractViolation::Alpha {
            actual: descriptor.alpha,
        });
    }
    let expected_pixels = usize::try_from(frame.width).ok().and_then(|width| {
        usize::try_from(frame.height).ok().and_then(|height| width.checked_mul(height))
    });
    if descriptor.alpha != frame.alpha {
        return Err(HeterogeneousCpuPrefixFrameContractViolation::Alpha { actual: frame.alpha });
    }
    if descriptor.width != frame.width
        || descriptor.height != frame.height
        || expected_pixels != Some(frame.data.len())
    {
        return Err(
            HeterogeneousCpuPrefixFrameContractViolation::PayloadExtent {
                descriptor_width: descriptor.width,
                descriptor_height: descriptor.height,
                payload_width: frame.width,
                payload_height: frame.height,
                payload_pixels: frame.data.len(),
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::BlendMode;
    use mondrian_core::{
        effect_data::{EffectNode, EffectType},
        PropertyValue, TimelineTime, WorkingRgbaF32Frame,
    };
    use mondrian_effects::{
        compile_reference_render_graph, EffectGraphBuilderState, EffectNodeExt, EffectRenderOp,
        PreparedEffectProgram,
    };

    const EXTENT: EffectFrameExtent = EffectFrameExtent::new(3, 2);
    const WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec2020;

    fn grant() -> HeterogeneousCpuPrefixBatchGrant {
        HeterogeneousCpuPrefixBatchGrant::new(
            EffectExecutionSessionConfig::uncached(16 * 1024 * 1024),
            EffectGraphExecutionBudget::new(
                16 * 1024 * 1024,
                16 * 1024 * 1024,
                16 * 1024 * 1024,
                32,
                64,
            ),
            4,
            16 * 1024 * 1024,
        )
    }

    fn graph() -> Arc<CompiledEffectGraph> {
        let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
        correction
            .set_static_value_by_parameter(
                &EffectType::BasicCorrection
                    .parameter_id("master_exposure")
                    .expect("built-in exposure parameter"),
                PropertyValue::Float(0.25),
            )
            .expect("enable Basic Correction GPU operation");
        let mut grain = EffectNode::with_defaults(EffectType::Grain);
        // This heterogeneous tracer deliberately exercises the frozen legacy
        // amount-only Grain dialect (GPU point tail); fresh Grain is v2 CPU-only.
        grain.properties = mondrian_effects::legacy_grain_properties();
        grain
            .set_static_value_by_parameter(
                &EffectType::Grain
                    .parameter_id("amount")
                    .expect("built-in grain amount parameter"),
                PropertyValue::Float(0.1),
            )
            .expect("enable Grain GPU operation");
        let effects = [
            EffectNode::with_defaults(EffectType::GaussianBlur),
            correction,
            grain,
        ];
        PreparedEffectProgram::prepare(&effects, &[], WORKING_SPACE)
            .expect("prepare graph")
            .evaluate(TimelineTime::ZERO)
            .expect("compile graph")
    }

    fn item(address: u32) -> HeterogeneousCpuPrefixBatchItem {
        let grant = grant();
        let route =
            PreparedHeterogeneousEffectRoute::prepare(graph(), EXTENT, grant.graph_execution())
                .expect("prepare heterogeneous route");
        HeterogeneousCpuPrefixBatchItem::new(
            address,
            route,
            CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                width: EXTENT.width(),
                height: EXTENT.height(),
                color_space: WORKING_SPACE,
                data: vec![[0.2, 0.4, 0.6, 1.0]; 6],
            }),
            WORKING_SPACE,
            19,
        )
    }

    fn solid_item(address: u32, color: Color) -> HeterogeneousCpuPrefixBatchItem {
        let grant = grant();
        let route =
            PreparedHeterogeneousEffectRoute::prepare(graph(), EXTENT, grant.graph_execution())
                .expect("prepare heterogeneous route");
        HeterogeneousCpuPrefixBatchItem::new_solid_color(
            address,
            route,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            color,
            WORKING_SPACE,
            19,
        )
    }

    fn two_frontier_graph() -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let sharpened = builder.add_unary_from(source, EffectRenderOp::Sharpen { amount: 0.4 });
        let output = builder.add_blend(blurred, sharpened, BlendMode::Screen, 0.6);
        builder.set_current_output(output);
        compile_reference_render_graph(builder.finish()).expect("compile two-frontier graph")
    }

    fn two_frontier_item(address: u32) -> HeterogeneousCpuPrefixBatchItem {
        let grant = grant();
        let route = PreparedHeterogeneousEffectRoute::prepare(
            two_frontier_graph(),
            EXTENT,
            grant.graph_execution(),
        )
        .expect("prepare two-frontier heterogeneous route");
        HeterogeneousCpuPrefixBatchItem::new(
            address,
            route,
            CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                width: EXTENT.width(),
                height: EXTENT.height(),
                color_space: WORKING_SPACE,
                data: vec![[0.2, 0.4, 0.6, 1.0]; 6],
            }),
            WORKING_SPACE,
            19,
        )
    }

    fn grant_with_retained_limit(
        max_batch_retained_bytes: u64,
    ) -> HeterogeneousCpuPrefixBatchGrant {
        let base = grant();
        HeterogeneousCpuPrefixBatchGrant::new(
            base.effect_session(),
            base.graph_execution(),
            base.max_batch_items(),
            max_batch_retained_bytes,
        )
    }

    #[test]
    fn original_control_deadline_survives_the_compositor_prefix_entry() {
        let item = item(7);
        let BatchSource::Ready(HeterogeneousCpuPrefixSource::WorkingFrame(input)) = item.source
        else {
            panic!("working source fixture");
        };
        let mut scratch = TimelineCompositeScratch::default();
        scratch.reconfigure_effect_execution(grant().effect_session());
        scratch.bind_effect_execution_generation(7);
        let mut poll = || None;
        let mut control = mondrian_effects::EffectProcessorControl::new(&mut poll);
        let deadline = std::time::Instant::now();
        control.bind_observation(mondrian_effects::EffectProcessorObservation {
            sink: None,
            deadline: Some(deadline),
        });
        let frame = input.rgba_f32();
        let result = scratch.execute_prepared_heterogeneous_cpu_prefix_with_control(
            item.route.work(),
            7,
            mondrian_effects::EffectFloatFrameView::new(
                EXTENT,
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    frame.alpha,
                ),
                frame.sampling,
                &frame.data,
            ),
            19,
            WORKING_SPACE,
            &mut control,
        );
        assert!(matches!(
            result,
            Err(PreparedHeterogeneousEffectWorkError::ExecutionStopped {
                generation: 7,
                reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired,
            })
        ));
        assert_eq!(control.deadline(), Some(deadline));
        assert_eq!(
            control.stop_reason(),
            Some(mondrian_effects::EffectProcessorStopReason::DeadlineExpired)
        );
        assert_eq!(scratch.effect_execution_diagnostics().generation, Some(7));
    }

    #[test]
    fn production_batch_observes_bound_deadline_without_custom_plugins() {
        let mut executor = HeterogeneousCpuPrefixBatchExecutor::default();
        executor.bind_processor_observation(mondrian_effects::EffectProcessorObservation {
            sink: None,
            deadline: Some(std::time::Instant::now()),
        });
        let request = HeterogeneousCpuPrefixBatchRequest::new(grant(), vec![item(7)]);
        let result = executor.execute(request, 7, || None);
        assert!(matches!(
            result,
            Err(HeterogeneousCpuPrefixBatchError::Stopped {
                reason: HeterogeneousCpuExecutionStopReason::DeadlineExpired,
            })
        ));
    }

    #[test]
    fn validation_rejects_duplicate_addresses_before_execution() {
        let request = HeterogeneousCpuPrefixBatchRequest::new(grant(), vec![item(7), item(7)]);
        assert!(matches!(
            request.validate(),
            Err(HeterogeneousCpuPrefixBatchError::DuplicateAddress { address: 7 })
        ));
    }

    #[test]
    fn gpu_recording_grant_is_validated_before_atomic_cpu_execution() {
        let request = HeterogeneousCpuPrefixBatchRequest::new(grant(), vec![item(7)]);
        let error = request
            .validate_gpu_recording_grant(HeterogeneousGpuResourceGrant::new(1, 1, 1, 0))
            .expect_err("GPU authority must be checked before CPU work");
        assert!(matches!(
            error,
            HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: crate::HeterogeneousGpuResourceKind::UploadBytes,
                ..
            }
        ));
    }

    #[test]
    fn stopped_atomic_batch_returns_no_partial_completion() {
        let request = HeterogeneousCpuPrefixBatchRequest::new(grant(), vec![item(1), item(2)]);
        let mut checkpoints = 0;
        let error = HeterogeneousCpuPrefixBatchExecutor::default()
            .execute(request, 11, || {
                checkpoints += 1;
                (checkpoints > 20).then_some(HeterogeneousCpuExecutionStopReason::Canceled)
            })
            .expect_err("controlled stop must discard the complete local batch");
        assert!(matches!(
            error,
            HeterogeneousCpuPrefixBatchError::Stopped {
                reason: HeterogeneousCpuExecutionStopReason::Canceled
            }
        ));
    }

    #[test]
    fn successful_batch_preserves_addresses_and_working_space_evidence() {
        let request = HeterogeneousCpuPrefixBatchRequest::new(grant(), vec![item(3), item(9)]);
        let output = HeterogeneousCpuPrefixBatchExecutor::default()
            .execute(request, 13, || None)
            .expect("execute CPU prefixes");
        assert_eq!(
            output
                .completions()
                .iter()
                .map(HeterogeneousCpuPrefixBatchCompletion::address)
                .collect::<Vec<_>>(),
            vec![3, 9]
        );
        assert!(output.completions().iter().all(|completion| {
            completion.completion().evidence().working_color_space() == WORKING_SPACE
        }));
    }

    #[test]
    fn procedural_solid_is_materialized_only_inside_validated_execution() {
        let source = Color { r: 0.2, g: 0.4, b: 0.6, a: 0.75 };
        let item = solid_item(5, source);
        assert_eq!(item.frame_extent(), EXTENT);

        let request = HeterogeneousCpuPrefixBatchRequest::new(grant(), vec![item]);
        request
            .validate()
            .expect("procedural source must validate without a pixel raster");
        let output = HeterogeneousCpuPrefixBatchExecutor::default()
            .execute(request, 17, || None)
            .expect("executor materializes the procedural source under the frozen grant");
        assert_eq!(output.completions().len(), 1);
        assert_eq!(output.completions()[0].address(), 5);
    }

    #[test]
    fn non_finite_procedural_solid_fails_before_execution() {
        let request = HeterogeneousCpuPrefixBatchRequest::new(
            grant(),
            vec![solid_item(8, Color { r: f32::NAN, g: 0.0, b: 0.0, a: 1.0 })],
        );
        assert!(matches!(
            request.validate(),
            Err(HeterogeneousCpuPrefixBatchError::NonFiniteSolidColor { address: 8 })
        ));
    }

    #[test]
    fn batch_budget_counts_every_retained_cpu_frontier_value() {
        const FRAME_BYTES: u64 = 3 * 2 * 16;
        let feedback_bytes =
            u64::try_from(mondrian_effects::EffectProcessorFeedbackBatch::storage_bytes())
                .expect("fixed feedback storage fits the resource byte domain");
        let one_item_retained_bytes = FRAME_BYTES * 3 + feedback_bytes;
        let item = two_frontier_item(5);
        assert_eq!(
            item.route.cpu_frontier_retained_bytes(),
            FRAME_BYTES * 2 + feedback_bytes
        );

        let undersized = HeterogeneousCpuPrefixBatchRequest::new(
            grant_with_retained_limit(one_item_retained_bytes - 1),
            vec![item.clone()],
        );
        assert!(matches!(
            undersized.validate(),
            Err(HeterogeneousCpuPrefixBatchError::BatchPixelBytesExceeded {
                required,
                limit
            }) if required == one_item_retained_bytes && limit == one_item_retained_bytes - 1
        ));

        let exact = HeterogeneousCpuPrefixBatchRequest::new(
            grant_with_retained_limit(one_item_retained_bytes * 2),
            vec![item, two_frontier_item(9)],
        );
        exact.validate().expect("exact two-item frontier budget");
        let output = HeterogeneousCpuPrefixBatchExecutor::default()
            .execute(exact, 17, || None)
            .expect("execute exactly admitted multi-frontier batch");
        assert!(output
            .completions()
            .iter()
            .all(|completion| { completion.completion().boundary_values().len() == 2 }));
    }

    #[test]
    fn validation_rejects_route_prepared_under_a_different_budget() {
        let request_grant = grant();
        let different_budget = EffectGraphExecutionBudget::new(
            8 * 1024 * 1024,
            8 * 1024 * 1024,
            8 * 1024 * 1024,
            32,
            64,
        );
        let route = PreparedHeterogeneousEffectRoute::prepare(graph(), EXTENT, different_budget)
            .expect("prepare route under different authority");
        let item = HeterogeneousCpuPrefixBatchItem::new(
            5,
            route,
            CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                width: EXTENT.width(),
                height: EXTENT.height(),
                color_space: WORKING_SPACE,
                data: vec![[0.2, 0.4, 0.6, 1.0]; 6],
            }),
            WORKING_SPACE,
            19,
        );
        let request = HeterogeneousCpuPrefixBatchRequest::new(request_grant, vec![item]);
        assert!(matches!(
            request.validate(),
            Err(HeterogeneousCpuPrefixBatchError::PreparedBudgetMismatch { address: 5 })
        ));
    }
}
