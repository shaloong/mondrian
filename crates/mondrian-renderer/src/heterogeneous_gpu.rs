//! Renderer-owned CPU-F32 → GPU-F32 Effect continuation execution.
//!
//! This Module consumes the exact handoff produced by
//! [`mondrian_effects::PreparedHeterogeneousCpuCompletion`]. It validates the
//! caller binding and graph-value token chain, imports native frontier surfaces
//! or uploads CPU pixels, and records the already-lowered GPU suffix. Recording, queue
//! submission, GPU completion, and optional CPU readback are distinct evidence
//! states; command recording is never reported as completion.

use crate::{
    color_frame::CpuAlphaMaskFrame, CpuColorFrame, GpuColorFrameAllocationPlan,
    GpuColorFrameIdAllocator, GpuColorFrameReadback, GpuColorFrameReadbackError,
    GpuColorFrameReadbackPlan, GpuColorFrameResource, GpuColorFrameResourceTable,
    GpuColorFrameResourceTableError, GpuColorFrameTextureFormat, GpuColorFrameUploadError,
    GpuColorFrameUploadPlan, GpuColorFrameUploader, GpuColorFrameWgpuResource,
    GpuColorFrameWgpuResourcePool, GpuColorFrameWgpuResourcePoolOptions, GpuCompositeError,
    GpuContext, GpuFrameCompositor,
};
use mondrian_core::{ExecutionCancellationToken, WorkingColorSpace, WorkingRgbaF32Frame};
use mondrian_effects::{
    EffectColorDomain, EffectCompletionToken, EffectExecutionEnvironment,
    EffectExecutionEnvironmentError, EffectExecutionLane, EffectExecutionLaneId,
    EffectExecutionTransfer, EffectFrameExtent, EffectGraphExecutionBudget,
    EffectGraphExecutionRequest, EffectGraphExecutionStep, EffectProcessingBackend,
    EffectValueFormat, EffectValueResidency, EffectWorkingPrecision, EffectWorkingPrecisions,
    HeterogeneousCpuCompletionEvidence, HeterogeneousCpuTransferEvidence,
    PreparedHeterogeneousCpuCompletion, PreparedHeterogeneousGpuDispatch,
    PreparedHeterogeneousGpuStep, PreparedHeterogeneousGpuSuffix,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const CPU_F32_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(1);
const GPU_F32_LANE: EffectExecutionLaneId = EffectExecutionLaneId::new(2);
const CPU_DISPATCH_COST: u32 = 10;
const GPU_DISPATCH_COST: u32 = 1;
const CPU_TO_GPU_TRANSFER_COST: u32 = 1;
pub(crate) const NATIVE_FRONTIER_STATUS_BYTES: u64 = std::mem::size_of::<u32>() as u64;
const HETEROGENEOUS_GPU_WAIT_SLICE: Duration = Duration::from_millis(10);
static NEXT_HETEROGENEOUS_GPU_BATCH_ID: AtomicU64 = AtomicU64::new(1);

/// Renderer-owned capability for the currently executable scene-linear
/// CPU-F32 → GPU-F32 Effect route.
///
/// Callers provide frame-local resource budgets, but never duplicate lane
/// identities, transfer direction, representation, or relative costs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeterogeneousGpuExecutionCapability {
    environment: EffectExecutionEnvironment,
}

impl HeterogeneousGpuExecutionCapability {
    /// Construct the renderer's exact heterogeneous execution environment.
    pub fn scene_linear_f32() -> Result<Self, EffectExecutionEnvironmentError> {
        let environment = EffectExecutionEnvironment::new(
            Arc::from([
                EffectExecutionLane::new(
                    CPU_F32_LANE,
                    EffectProcessingBackend::Cpu,
                    EffectWorkingPrecisions::FLOAT32,
                    CPU_DISPATCH_COST,
                ),
                EffectExecutionLane::new(
                    GPU_F32_LANE,
                    EffectProcessingBackend::Gpu,
                    EffectWorkingPrecisions::FLOAT32,
                    GPU_DISPATCH_COST,
                ),
            ]),
            Arc::from([EffectExecutionTransfer::new(
                CPU_F32_LANE,
                EffectWorkingPrecision::Float32,
                GPU_F32_LANE,
                EffectWorkingPrecision::Float32,
                CPU_TO_GPU_TRANSFER_COST,
            )]),
        )?;
        Ok(Self { environment })
    }

    /// Validated execution environment consumed by heterogeneous preparation.
    pub const fn environment(&self) -> &EffectExecutionEnvironment {
        &self.environment
    }

    /// Build the exact graph-value request for one scene-linear frame.
    pub const fn request(
        &self,
        frame_extent: EffectFrameExtent,
        budget: EffectGraphExecutionBudget,
    ) -> EffectGraphExecutionRequest {
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        EffectGraphExecutionRequest::new(
            frame_extent,
            EffectValueResidency::new(CPU_F32_LANE, format),
            EffectValueResidency::new(GPU_F32_LANE, format),
            budget,
        )
    }
}

/// Immutable identity expected by the caller for one GPU continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeterogeneousGpuContinuationBinding {
    graph_fingerprint: [u8; 32],
    generation: u64,
    frame_extent: EffectFrameExtent,
    frame_seed: i64,
    working_color_space: WorkingColorSpace,
}

impl HeterogeneousGpuContinuationBinding {
    /// Bind a continuation to one graph, generation, frame, and working-space
    /// identity.
    pub const fn new(
        graph_fingerprint: [u8; 32],
        generation: u64,
        frame_extent: EffectFrameExtent,
        frame_seed: i64,
        working_color_space: WorkingColorSpace,
    ) -> Self {
        Self {
            graph_fingerprint,
            generation,
            frame_extent,
            frame_seed,
            working_color_space,
        }
    }

    /// Complete compiled-graph semantic fingerprint.
    pub const fn graph_fingerprint(self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Caller-owned execution generation.
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Exact frame extent.
    pub const fn frame_extent(self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Deterministic frame seed.
    pub const fn frame_seed(self) -> i64 {
        self.frame_seed
    }

    /// Sequence working-space identity carried by the CPU and GPU frame.
    pub const fn working_color_space(self) -> WorkingColorSpace {
        self.working_color_space
    }
}

/// Explicit renderer resource grant for one continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeterogeneousGpuResourceGrant {
    max_upload_bytes: u64,
    max_device_bytes: u64,
    max_device_materializations: u64,
    max_readback_bytes: u64,
}

impl HeterogeneousGpuResourceGrant {
    /// Construct exact upload-byte, physical-device-byte, physical-texture,
    /// and optional readback-byte limits.
    pub const fn new(
        max_upload_bytes: u64,
        max_device_bytes: u64,
        max_device_materializations: u64,
        max_readback_bytes: u64,
    ) -> Self {
        Self {
            max_upload_bytes,
            max_device_bytes,
            max_device_materializations,
            max_readback_bytes,
        }
    }

    /// Maximum bytes transferred into the GPU.
    pub const fn max_upload_bytes(self) -> u64 {
        self.max_upload_bytes
    }

    /// Maximum physical device bytes admitted for this Adapter recording.
    pub const fn max_device_bytes(self) -> u64 {
        self.max_device_bytes
    }

    /// Maximum physical textures retained by this Adapter recording.
    pub const fn max_device_materializations(self) -> u64 {
        self.max_device_materializations
    }

    /// Maximum padded readback bytes. Zero forbids readback.
    pub const fn max_readback_bytes(self) -> u64 {
        self.max_readback_bytes
    }
}

/// Immutable upload and physical device-residency demand known before any CPU
/// prefix pixels execute.
///
/// The device value describes this wgpu Adapter's current one-command-buffer,
/// non-aliasing recording strategy. It is deliberately distinct from the
/// abstract graph plan's optimal live-set peak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeterogeneousGpuRecordingRequirements {
    upload_bytes: u64,
    device_bytes: u64,
    device_materializations: u64,
    readback_bytes: u64,
}

impl HeterogeneousGpuRecordingRequirements {
    pub(crate) fn from_prepared(
        plan: &mondrian_effects::CompiledEffectValueExecutionPlan,
        suffix: &PreparedHeterogeneousGpuSuffix,
    ) -> Result<Self, HeterogeneousGpuContinuationError> {
        let physical = gpu_recording_device_demand(plan, suffix)?;
        Ok(Self {
            upload_bytes: plan.transfer_bytes(),
            device_bytes: physical.bytes.max(plan.peak_device_bytes()),
            device_materializations: physical
                .materializations
                .max(plan.peak_device_materializations()),
            readback_bytes: 0,
        })
    }

    /// Exact CPU-to-GPU upload bytes.
    pub const fn upload_bytes(self) -> u64 {
        self.upload_bytes
    }

    /// Conservative physical device bytes required while recording and
    /// executing the one-submission suffix.
    pub const fn device_bytes(self) -> u64 {
        self.device_bytes
    }

    /// Conservative physical texture count for the one-submission recording.
    pub const fn device_materializations(self) -> u64 {
        self.device_materializations
    }

    /// Headroom offered to native surfaces while preserving the full CPU
    /// fallback grant and the transient validation buffers.
    pub fn native_frontier_headroom(self, grant: HeterogeneousGpuResourceGrant) -> usize {
        if self.device_materializations >= grant.max_device_materializations()
            || grant.max_readback_bytes() < NATIVE_FRONTIER_STATUS_BYTES
        {
            return 0;
        }
        let bytes = grant
            .max_device_bytes()
            .saturating_sub(self.device_bytes)
            .saturating_sub(NATIVE_FRONTIER_STATUS_BYTES * 2);
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }

    /// Include surfaces and status buffers live through an inline validation submission.
    pub(crate) fn with_inline_device_frontiers(
        mut self,
        completion: &PreparedHeterogeneousCpuCompletion,
    ) -> Result<Self, HeterogeneousGpuContinuationError> {
        let overflow = || HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "native_frontier_byte_count",
        };
        for frame in completion.boundary_values().iter().filter_map(|value| value.device_frame()) {
            self.device_bytes = self
                .device_bytes
                .checked_add(frame.retained_bytes() as u64)
                .and_then(|bytes| bytes.checked_add(NATIVE_FRONTIER_STATUS_BYTES * 2))
                .ok_or_else(overflow)?;
            self.device_materializations =
                self.device_materializations.checked_add(1).ok_or_else(overflow)?;
            self.readback_bytes = self
                .readback_bytes
                .checked_add(NATIVE_FRONTIER_STATUS_BYTES)
                .ok_or_else(overflow)?;
        }
        Ok(self)
    }

    /// Reject a resource decision before CPU prefix execution begins.
    pub fn validate(
        self,
        grant: HeterogeneousGpuResourceGrant,
    ) -> Result<(), HeterogeneousGpuContinuationError> {
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::UploadBytes,
            self.upload_bytes,
            grant.max_upload_bytes(),
        )?;
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::DeviceBytes,
            self.device_bytes,
            grant.max_device_bytes(),
        )?;
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::DeviceMaterializations,
            self.device_materializations,
            grant.max_device_materializations(),
        )?;
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::ReadbackBytes,
            self.readback_bytes,
            grant.max_readback_bytes(),
        )
    }
}

/// Complete request for recording one exact GPU continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeterogeneousGpuContinuationRequest {
    binding: HeterogeneousGpuContinuationBinding,
    grant: HeterogeneousGpuResourceGrant,
}

impl HeterogeneousGpuContinuationRequest {
    /// Construct a request from caller identity and resource authority.
    pub const fn new(
        binding: HeterogeneousGpuContinuationBinding,
        grant: HeterogeneousGpuResourceGrant,
    ) -> Self {
        Self { binding, grant }
    }

    /// Caller identity binding.
    pub const fn binding(self) -> HeterogeneousGpuContinuationBinding {
        self.binding
    }

    /// Resource authority.
    pub const fn grant(self) -> HeterogeneousGpuResourceGrant {
        self.grant
    }
}

/// Opaque process-local identity binding one recorded continuation through
/// submission and completion evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HeterogeneousGpuBatchId(u64);

impl HeterogeneousGpuBatchId {
    /// Numeric identity for bounded diagnostics and tests.
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[cfg(target_os = "windows")]
pub(crate) use crate::dx12_shared_frame::WindowsDeviceFrontierAdmission as DeviceFrontierAdmission;
#[cfg(target_os = "macos")]
pub(crate) use crate::metal_shared_frame::MetalSharedFrameAdmission as DeviceFrontierAdmission;
#[cfg(target_os = "linux")]
pub(crate) use crate::vulkan_shared_frame::VulkanSharedFrameAdmission as DeviceFrontierAdmission;

/// Renderer resources borrowed while recording into a caller-owned command
/// encoder and texture table.
pub struct HeterogeneousGpuRecordResources<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    encoder: &'a mut dyn crate::gpu_command::GpuCommandEncoder,
    ids: &'a mut GpuColorFrameIdAllocator,
    table: &'a mut GpuColorFrameResourceTable<GpuColorFrameWgpuResource>,
    compositor: &'a GpuFrameCompositor,
    resource_pool: Option<&'a Arc<GpuColorFrameWgpuResourcePool>>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    device_frontier: Option<(
        &'a mut DeviceFrontierAdmission,
        &'a ExecutionCancellationToken,
        Instant,
    )>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    inline_device_frontier: Option<&'a DeviceFrontierAdmission>,
}

impl<'a> HeterogeneousGpuRecordResources<'a> {
    /// Bind the caller-owned GPU recording resources.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: &'a wgpu::Device,
        queue: &'a wgpu::Queue,
        encoder: &'a mut dyn crate::gpu_command::GpuCommandEncoder,
        ids: &'a mut GpuColorFrameIdAllocator,
        table: &'a mut GpuColorFrameResourceTable<GpuColorFrameWgpuResource>,
        compositor: &'a GpuFrameCompositor,
        resource_pool: Option<&'a Arc<GpuColorFrameWgpuResourcePool>>,
    ) -> Self {
        Self {
            device,
            queue,
            encoder,
            ids,
            table,
            compositor,
            resource_pool,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            device_frontier: None,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            inline_device_frontier: None,
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    pub(crate) fn bind_inline_device_frontier(
        &mut self,
        admission: Option<&'a DeviceFrontierAdmission>,
    ) {
        self.inline_device_frontier = admission;
    }

    /// Consume one CPU completion and record its exact GPU suffix.
    pub fn record(
        &mut self,
        request: HeterogeneousGpuContinuationRequest,
        completion: PreparedHeterogeneousCpuCompletion,
    ) -> Result<HeterogeneousGpuRecordedContinuation, HeterogeneousGpuContinuationError> {
        record_heterogeneous_gpu_continuation(self, request, completion)
    }
}

/// Resource dimension rejected by the continuation grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeterogeneousGpuResourceKind {
    /// CPU-to-GPU payload bytes.
    UploadBytes,
    /// Plan-proven peak device residency.
    DeviceBytes,
    /// Physical textures retained by the Adapter recording.
    DeviceMaterializations,
    /// Padded GPU-to-CPU readback bytes.
    ReadbackBytes,
}

/// Why an exact heterogeneous GPU continuation could not advance.
#[derive(Debug, thiserror::Error)]
pub enum HeterogeneousGpuContinuationError {
    /// No new process-local continuation batch identity remains.
    #[error("heterogeneous GPU continuation batch identity space is exhausted")]
    BatchIdentityExhausted,
    /// A prior submitted attempt failed without complete reusable-resource
    /// evidence, so this runtime can no longer admit another frame.
    #[error("heterogeneous GPU continuation runtime is poisoned after submitted work failed")]
    RuntimePoisoned,
    /// Caller identity does not match the CPU completion.
    #[error("heterogeneous GPU continuation binding mismatch for {field}")]
    BindingMismatch {
        /// Stable mismatched field name.
        field: &'static str,
    },
    /// The completion's graph-value plan and evidence disagree.
    #[error("invalid heterogeneous GPU continuation plan: {reason}")]
    InvalidPlan {
        /// Stable invariant name.
        reason: &'static str,
    },
    /// The renderer currently executes only scene-linear Float32 suffixes.
    #[error("heterogeneous GPU continuation does not support Effect domain {domain:?}")]
    UnsupportedEffectDomain {
        /// Rejected suffix processing domain.
        domain: EffectColorDomain,
    },
    /// A required resource exceeds caller authority.
    #[error(
        "heterogeneous GPU continuation requires {required} {kind:?}, exceeding grant {limit}"
    )]
    ResourceGrantExceeded {
        /// Rejected resource dimension.
        kind: HeterogeneousGpuResourceKind,
        /// Required amount in the named resource dimension.
        required: u64,
        /// Granted limit in the named resource dimension.
        limit: u64,
    },
    /// GPU frame identity allocation failed.
    #[error(transparent)]
    FrameIdentity(#[from] crate::GpuColorFrameIdAllocationError),
    /// A distinct GPU copy output handle could not preserve the input frame
    /// contract.
    #[error(transparent)]
    FrameHandle(#[from] crate::GpuColorFrameHandleError),
    /// The compositor could not allocate its process-unique binding identity.
    #[error(transparent)]
    CompositorCreate(#[from] crate::GpuColorFrameBindGroupCacheKeyAllocationError),
    /// CPU pixels could not be packed for upload.
    #[error("heterogeneous GPU upload plan failed: {0:?}")]
    UploadPlan(GpuColorFrameUploadError),
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[error("heterogeneous native frontier admission failed: {0}")]
    DeviceFrontier(#[source] crate::shared_frame_validation::SharedFrameError),
    /// The shared renderer resource table rejected a resource.
    #[error("heterogeneous GPU resource table failed: {0:?}")]
    ResourceTable(GpuColorFrameResourceTableError),
    /// GPU suffix command recording failed.
    #[error("heterogeneous GPU suffix recording failed: {0}")]
    GpuRecord(#[from] GpuCompositeError),
    /// The completed image could not acquire its exact CPU readback storage.
    /// GPU completion is proven, so its healthy resources remain reusable.
    #[error("heterogeneous GPU readback cannot allocate {required_bytes} CPU bytes")]
    ReadbackAllocationUnavailable {
        /// Exact raster allocation requested by the canonical materializer.
        required_bytes: usize,
    },
    /// Completed GPU image samples cannot form the declared complete Float frame.
    /// This is a frame refusal after observed completion, not a device failure.
    #[error(transparent)]
    FrameContract(#[from] mondrian_effects::EffectFloatFrameError),
    /// GPU output readback planning or recording failed.
    #[error("heterogeneous GPU readback failed: {0:?}")]
    Readback(GpuColorFrameReadbackError),
    /// Waiting for the exact submitted work failed.
    #[error("heterogeneous GPU submission wait failed: {reason}")]
    DevicePoll {
        /// Backend diagnostic.
        reason: String,
    },
    /// Caller cancellation became authoritative before readback completed.
    #[error("heterogeneous GPU continuation was canceled")]
    Canceled,
    /// The caller's non-renewing monotonic deadline expired before readback completed.
    #[error("heterogeneous GPU continuation exceeded its monotonic deadline")]
    DeadlineExceeded,
    /// The wgpu map callback disappeared before reporting a result.
    #[error("heterogeneous GPU readback map callback was dropped")]
    MapCallbackDropped,
    /// Mapping the readback buffer failed.
    #[error("heterogeneous GPU readback mapping failed: {reason}")]
    MapFailed {
        /// Backend diagnostic.
        reason: String,
    },
    /// Mapped scalar output could not form RGBA pixels.
    #[error("heterogeneous GPU readback returned {components} scalar components")]
    InvalidReadbackComponents {
        /// Scalar component count.
        components: usize,
    },
}

/// Evidence that CPU pixels were uploaded and the exact GPU suffix was
/// recorded into a caller-owned encoder.
///
/// This state proves no queue submission and no GPU completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeterogeneousGpuRecordedEvidence {
    batch_id: HeterogeneousGpuBatchId,
    graph_fingerprint: [u8; 32],
    generation: u64,
    frame_extent: EffectFrameExtent,
    frame_seed: i64,
    uploads: Arc<[HeterogeneousCpuTransferEvidence]>,
    output_signal: EffectCompletionToken,
    gpu_nodes: Arc<[mondrian_effects::EffectGraphNodeId]>,
    upload_bytes: u64,
    peak_device_bytes: u64,
    peak_device_materializations: u64,
    recorded_device_bytes: u64,
    recorded_device_materializations: u64,
}

impl HeterogeneousGpuRecordedEvidence {
    /// Opaque record/submission/completion correlation identity.
    pub const fn batch_id(&self) -> HeterogeneousGpuBatchId {
        self.batch_id
    }

    /// Compiled graph represented by the recorded continuation.
    pub const fn graph_fingerprint(&self) -> [u8; 32] {
        self.graph_fingerprint
    }

    /// Caller execution generation.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact frame extent.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Deterministic frame seed.
    pub const fn frame_seed(&self) -> i64 {
        self.frame_seed
    }

    /// Exact CPU-frontier materializations and upload token chains recorded in
    /// this batch.
    pub fn uploads(&self) -> &[HeterogeneousCpuTransferEvidence] {
        &self.uploads
    }

    /// Final graph token that remains pending until GPU completion.
    pub const fn output_signal(&self) -> EffectCompletionToken {
        self.output_signal
    }

    /// Exact GPU suffix nodes in compiled topology order.
    pub fn gpu_nodes(&self) -> &[mondrian_effects::EffectGraphNodeId] {
        &self.gpu_nodes
    }

    /// Exact uploaded bytes.
    pub const fn upload_bytes(&self) -> u64 {
        self.upload_bytes
    }

    /// Graph-plan peak device bytes.
    pub const fn peak_device_bytes(&self) -> u64 {
        self.peak_device_bytes
    }

    /// Graph-plan peak live device materializations.
    pub const fn peak_device_materializations(&self) -> u64 {
        self.peak_device_materializations
    }

    /// Actual device bytes retained by this one-submission wgpu recording
    /// strategy. This can exceed the abstract plan peak when DAG releases
    /// cannot physically alias textures inside the same command buffer.
    pub const fn recorded_device_bytes(&self) -> u64 {
        self.recorded_device_bytes
    }

    /// Physical textures retained by this one-submission recording strategy.
    pub const fn recorded_device_materializations(&self) -> u64 {
        self.recorded_device_materializations
    }
}

struct RetainedGpuResources {
    resources: Vec<GpuColorFrameResource<GpuColorFrameWgpuResource>>,
    pool: Option<Arc<GpuColorFrameWgpuResourcePool>>,
    reusable: bool,
}

impl RetainedGpuResources {
    fn new(
        resources: Vec<GpuColorFrameResource<GpuColorFrameWgpuResource>>,
        pool: Option<Arc<GpuColorFrameWgpuResourcePool>>,
    ) -> Self {
        Self { resources, pool, reusable: false }
    }

    fn mark_completed(&mut self) {
        self.reusable = true;
    }
}

impl Drop for RetainedGpuResources {
    fn drop(&mut self) {
        if self.reusable
            && let Some(pool) = &self.pool
        {
            for resource in self.resources.drain(..) {
                pool.release(resource);
            }
        }
    }
}

/// Exact GPU continuation recorded into a caller-owned encoder.
///
/// The output handle can immediately feed later passes recorded in the same
/// encoder and resource table.
pub struct HeterogeneousGpuRecordedContinuation {
    output: crate::GpuColorFrameHandle,
    evidence: HeterogeneousGpuRecordedEvidence,
    retained_resources: RetainedGpuResources,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    validation: Vec<crate::shared_frame_validation::SharedFrameValidationStatus>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(crate) acquires: Vec<crate::context::VulkanShaderAcquire>,
}

impl HeterogeneousGpuRecordedContinuation {
    /// GPU output usable by later commands in the same encoder.
    pub const fn output(&self) -> &crate::GpuColorFrameHandle {
        &self.output
    }

    /// Recording-only evidence.
    pub const fn evidence(&self) -> &HeterogeneousGpuRecordedEvidence {
        &self.evidence
    }

    /// Assert that a Presentation Adapter submitted the command buffer
    /// containing this record.
    ///
    /// The renderer cannot inspect a caller-owned command buffer after
    /// submission. This is therefore an explicit trusted Adapter assertion,
    /// correlated by the renderer-owned batch identity; it is not self-proving
    /// execution evidence. The returned state still proves no GPU completion.
    pub fn assert_adapter_submission(
        self,
        submission_index: wgpu::SubmissionIndex,
    ) -> HeterogeneousGpuSubmittedContinuation {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        assert!(
            self.acquires.is_empty(),
            "Vulkan frame must submit its acquire with the consumer"
        );
        self.bind_submission(
            submission_index,
            HeterogeneousGpuSubmissionAuthority::TrustedAdapterAssertion,
        )
    }

    fn bind_renderer_owned_submission(
        self,
        submission_index: wgpu::SubmissionIndex,
    ) -> HeterogeneousGpuSubmittedContinuation {
        self.bind_submission(
            submission_index,
            HeterogeneousGpuSubmissionAuthority::RendererOwnedBatch,
        )
    }

    fn bind_submission(
        self,
        submission_index: wgpu::SubmissionIndex,
        authority: HeterogeneousGpuSubmissionAuthority,
    ) -> HeterogeneousGpuSubmittedContinuation {
        HeterogeneousGpuSubmittedContinuation {
            output: self.output,
            evidence: HeterogeneousGpuSubmittedEvidence {
                recorded: self.evidence,
                submission_index,
                authority,
            },
            retained_resources: self.retained_resources,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            validation: self.validation,
        }
    }
}

/// Authority that associated a recorded batch with one queue submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeterogeneousGpuSubmissionAuthority {
    /// The renderer owned the encoder through `finish` and `Queue::submit`.
    RendererOwnedBatch,
    /// A Presentation Adapter asserted that its submitted command buffer
    /// contains this renderer-owned batch identity.
    TrustedAdapterAssertion,
}

/// Evidence that the encoder containing the continuation was submitted.
///
/// Upload and output tokens remain pending until the exact submission
/// completes.
#[derive(Debug, Clone)]
pub struct HeterogeneousGpuSubmittedEvidence {
    recorded: HeterogeneousGpuRecordedEvidence,
    submission_index: wgpu::SubmissionIndex,
    authority: HeterogeneousGpuSubmissionAuthority,
}

impl HeterogeneousGpuSubmittedEvidence {
    /// Opaque identity shared with Recorded and Completed evidence.
    pub const fn batch_id(&self) -> HeterogeneousGpuBatchId {
        self.recorded.batch_id
    }

    /// Recording evidence bound to this submission.
    pub const fn recorded(&self) -> &HeterogeneousGpuRecordedEvidence {
        &self.recorded
    }

    /// Exact wgpu queue submission identity.
    pub const fn submission_index(&self) -> &wgpu::SubmissionIndex {
        &self.submission_index
    }

    /// Authority that bound the renderer batch to this submission.
    pub const fn authority(&self) -> HeterogeneousGpuSubmissionAuthority {
        self.authority
    }
}

/// GPU continuation admitted to one exact queue submission.
pub struct HeterogeneousGpuSubmittedContinuation {
    output: crate::GpuColorFrameHandle,
    evidence: HeterogeneousGpuSubmittedEvidence,
    retained_resources: RetainedGpuResources,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    validation: Vec<crate::shared_frame_validation::SharedFrameValidationStatus>,
}

impl HeterogeneousGpuSubmittedContinuation {
    /// GPU output retained while the submission is in flight.
    pub const fn output(&self) -> &crate::GpuColorFrameHandle {
        &self.output
    }

    /// Submission evidence.
    pub const fn evidence(&self) -> &HeterogeneousGpuSubmittedEvidence {
        &self.evidence
    }

    /// Wait for this exact submission before one non-renewing monotonic
    /// deadline and prove upload plus suffix completion.
    pub fn wait_until(
        self,
        device: &wgpu::Device,
        deadline: Instant,
    ) -> Result<HeterogeneousGpuCompletedContinuation, HeterogeneousGpuContinuationError> {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(HeterogeneousGpuContinuationError::DeadlineExceeded);
        }
        match device.poll(wgpu::PollType::Wait {
            submission_index: Some(self.evidence.submission_index.clone()),
            timeout: Some(timeout),
        }) {
            Ok(_) => {}
            Err(wgpu::PollError::Timeout) => {
                return Err(HeterogeneousGpuContinuationError::DeadlineExceeded);
            }
            Err(error) => {
                return Err(HeterogeneousGpuContinuationError::DevicePoll {
                    reason: error.to_string(),
                });
            }
        }
        self.complete_after_observed_submission()
    }

    /// Register a short completion callback for an Adapter-owned submission.
    ///
    /// The Adapter must call this immediately after binding this continuation
    /// to the [`wgpu::SubmissionIndex`] returned by the `Queue::submit` that
    /// contains its recorded commands. `wgpu` invokes the callback only after
    /// all work submitted before this registration has completed. Work from a
    /// shared queue that races ahead of registration can therefore delay this
    /// callback conservatively, but cannot make it fire early.
    ///
    /// The callback runs inside whichever later `Queue::submit`,
    /// `Device::poll`, or Instance poll drives `wgpu`; it must remain short.
    /// Window adapters should only `try_send` the completed value to their
    /// event-loop inbox and perform generation validation plus publication on
    /// a later UI tick.
    pub fn register_completion_callback(
        self,
        queue: &wgpu::Queue,
        callback: impl FnOnce(Result<HeterogeneousGpuCompletedContinuation, HeterogeneousGpuContinuationError>)
            + Send
            + 'static,
    ) {
        queue.on_submitted_work_done(move || {
            callback(self.complete_after_observed_submission());
        });
    }

    pub(crate) fn complete_after_observed_submission(
        mut self,
    ) -> Result<HeterogeneousGpuCompletedContinuation, HeterogeneousGpuContinuationError> {
        self.retained_resources.mark_completed();
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        for validation in self.validation {
            validation
                .complete()
                .map_err(HeterogeneousGpuContinuationError::DeviceFrontier)?;
        }
        Ok(HeterogeneousGpuCompletedContinuation {
            output: self.output,
            evidence: HeterogeneousGpuCompletedEvidence {
                submitted: self.evidence,
                readback_bytes: None,
            },
            _retained_resources: self.retained_resources,
        })
    }
}

/// Evidence that upload and the exact GPU suffix completed.
#[derive(Debug, Clone)]
pub struct HeterogeneousGpuCompletedEvidence {
    submitted: HeterogeneousGpuSubmittedEvidence,
    readback_bytes: Option<u64>,
}

impl HeterogeneousGpuCompletedEvidence {
    /// Opaque identity shared with Recorded and Submitted evidence.
    pub const fn batch_id(&self) -> HeterogeneousGpuBatchId {
        self.submitted.batch_id()
    }

    /// Exact submission whose GPU work completed.
    pub const fn submitted(&self) -> &HeterogeneousGpuSubmittedEvidence {
        &self.submitted
    }

    /// Recording identity and token chain that completed.
    pub const fn recorded(&self) -> &HeterogeneousGpuRecordedEvidence {
        self.submitted.recorded()
    }

    /// Completed upload token chains.
    pub fn completed_uploads(&self) -> &[HeterogeneousCpuTransferEvidence] {
        &self.submitted.recorded.uploads
    }

    /// Completed final graph-output token.
    pub const fn completed_output_token(&self) -> EffectCompletionToken {
        self.submitted.recorded.output_signal
    }

    /// Padded bytes read back to CPU, if an explicit readback completed.
    pub const fn readback_bytes(&self) -> Option<u64> {
        self.readback_bytes
    }
}

/// GPU continuation whose exact queue submission completed.
pub struct HeterogeneousGpuCompletedContinuation {
    output: crate::GpuColorFrameHandle,
    evidence: HeterogeneousGpuCompletedEvidence,
    _retained_resources: RetainedGpuResources,
}

impl HeterogeneousGpuCompletedContinuation {
    /// Completed GPU output.
    pub const fn output(&self) -> &crate::GpuColorFrameHandle {
        &self.output
    }

    /// GPU completion evidence.
    pub const fn evidence(&self) -> &HeterogeneousGpuCompletedEvidence {
        &self.evidence
    }
}

/// Completed GPU continuation materialized back into a CPU working frame.
pub struct HeterogeneousGpuCompletedFrame {
    frame: CpuColorFrame,
    evidence: HeterogeneousGpuCompletedEvidence,
}

impl HeterogeneousGpuCompletedFrame {
    /// CPU working frame after the exact GPU suffix.
    pub const fn frame(&self) -> &CpuColorFrame {
        &self.frame
    }

    /// Completion evidence including explicit readback.
    pub const fn evidence(&self) -> &HeterogeneousGpuCompletedEvidence {
        &self.evidence
    }

    /// Consume the result into its CPU frame.
    pub fn into_frame(self) -> CpuColorFrame {
        self.frame
    }
}

/// Record one exact CPU-completed heterogeneous continuation into
/// caller-owned renderer resources.
fn admit_device_frontier(
    resources: &mut HeterogeneousGpuRecordResources<'_>,
    binding: HeterogeneousGpuContinuationBinding,
    frame: mondrian_effects::EffectGpuFrontierFrame,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    validation: &mut Vec<crate::shared_frame_validation::SharedFrameValidationStatus>,
    #[cfg(any(target_os = "linux", target_os = "windows"))] acquires: &mut Vec<
        crate::context::VulkanShaderAcquire,
    >,
) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, HeterogeneousGpuContinuationError> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let extent = binding.frame_extent();
        let handle = crate::GpuColorFrameHandle::new(
            resources.ids.allocate()?,
            crate::ColorFrameDescriptor {
                width: extent.width(),
                height: extent.height(),
                color_space: crate::ColorFrameSpace::Working(binding.working_color_space()),
                domain: crate::ColorFrameDomain::Working,
                encoding: crate::ColorFrameEncoding::LinearFloat,
                residency: crate::ColorFrameResidency::Gpu,
                alpha: frame.request().transfer().format().alpha(),
            },
            GpuColorFrameTextureFormat::Rgba32Float,
            "heterogeneous-effect-native-frontier",
        )?;
        if let Some(admission) = resources.inline_device_frontier {
            let recorded = admission
                .record_frontier(frame, handle, resources.encoder)
                .map_err(HeterogeneousGpuContinuationError::DeviceFrontier)?;
            #[cfg(target_os = "macos")]
            let (frame, status) = recorded;
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            let (frame, status, acquire) = recorded;
            #[cfg(target_os = "linux")]
            acquires.push(acquire);
            #[cfg(target_os = "windows")]
            acquires.extend(acquire);
            validation.push(status);
            return Ok(frame);
        }
        let (admission, cancellation, deadline) = resources.device_frontier.as_mut().ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "missing_device_frontier_owner",
            },
        )?;
        let grant = DeviceFrontierAdmission::required_bytes(&handle).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan { reason: "native_frontier_size" },
        )?;
        admission
            .admit_frontier(frame, handle, grant, *deadline, || {
                cancellation.is_canceled()
            })
            .map_err(HeterogeneousGpuContinuationError::DeviceFrontier)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (resources, binding, frame);
        Err(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "unsupported_device_frontier",
        })
    }
}

pub fn record_heterogeneous_gpu_continuation(
    resources: &mut HeterogeneousGpuRecordResources<'_>,
    request: HeterogeneousGpuContinuationRequest,
    completion: PreparedHeterogeneousCpuCompletion,
) -> Result<HeterogeneousGpuRecordedContinuation, HeterogeneousGpuContinuationError> {
    validate_completion(request, &completion)?;
    let sampling = completion
        .boundary_values()
        .first()
        .and_then(|value| value.cpu_frame().map(|frame| frame.sampling()))
        .ok_or(HeterogeneousGpuContinuationError::InvalidPlan { reason: "gpu_frontier_missing" })?;
    validate_gpu_readback_sampling(&completion, sampling)?;
    let batch_id = allocate_heterogeneous_gpu_batch_id()?;
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let inline = resources.inline_device_frontier.is_some()
        && completion.boundary_values().iter().any(|value| value.device_frame().is_some());
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let inline = false;
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let mut validation = Vec::new();
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let mut acquires = Vec::new();
    let inline_requirements = if inline {
        let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
            completion.execution_plan(),
            completion.gpu_suffix(),
        )?
        .with_inline_device_frontiers(&completion)?;
        requirements.validate(request.grant())?;
        Some(requirements)
    } else {
        None
    };
    let (boundary_values, execution_plan, gpu_suffix, cpu_evidence) = completion.into_parts();
    let binding = request.binding();
    let recorded_device = gpu_recording_device_demand(&execution_plan, &gpu_suffix)?;
    let mut uploaded_handles = HashMap::with_capacity(boundary_values.len());
    let mut upload_bytes = 0_u64;
    let native_bytes = boundary_values
        .iter()
        .filter_map(|value| value.device_frame())
        .try_fold(0_u64, |bytes, frame| {
            bytes.checked_add(frame.retained_bytes() as u64)
        })
        .ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "native_frontier_byte_count",
        })?;
    if !inline && native_bytes != 0 {
        // The stable texture is already in the graph allocation plan. Retain
        // the unsettled native frames and one validation status pair alongside it.
        let bytes = recorded_device
            .bytes
            .max(execution_plan.peak_device_bytes())
            .checked_add(native_bytes)
            .and_then(|bytes| bytes.checked_add(NATIVE_FRONTIER_STATUS_BYTES * 2))
            .ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "native_frontier_byte_count",
            })?;
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::DeviceBytes,
            bytes,
            request.grant().max_device_bytes(),
        )?;
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::DeviceMaterializations,
            recorded_device
                .materializations
                .max(execution_plan.peak_device_materializations())
                .saturating_add(1),
            request.grant().max_device_materializations(),
        )?;
        enforce_resource_grant(
            HeterogeneousGpuResourceKind::ReadbackBytes,
            NATIVE_FRONTIER_STATUS_BYTES,
            request.grant().max_readback_bytes(),
        )?;
    }
    let upload_result = (|| {
        for boundary in boundary_values {
            let (transfer, frame) = boundary.into_parts();
            if uploaded_handles.contains_key(&transfer.gpu_materialization()) {
                return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "gpu_frontier_materialization_reused",
                });
            }
            use mondrian_effects::HeterogeneousFrontierFrame;
            let uploaded = match frame {
                HeterogeneousFrontierFrame::Device(frame) => admit_device_frontier(
                    resources,
                    binding,
                    frame,
                    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
                    &mut validation,
                    #[cfg(any(target_os = "linux", target_os = "windows"))]
                    &mut acquires,
                )?,
                HeterogeneousFrontierFrame::Cpu(frame) => {
                    if frame.format() != transfer.format() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "frontier_actual_format_mismatch",
                        });
                    }
                    let (extent, format, sampling, pixels) = frame.into_parts();
                    if extent != binding.frame_extent() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "frontier_actual_extent_mismatch",
                        });
                    }
                    upload_bytes += u64::from(extent.width()) * u64::from(extent.height()) * 16;
                    let width = extent.width();
                    let height = extent.height();
                    let upload_plan = match transfer.format().domain() {
                        EffectColorDomain::SceneLinearRgb => {
                            let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
                                sampling,
                                alpha: format.alpha(),
                                width,
                                height,
                                color_space: binding.working_color_space(),
                                data: pixels,
                            });
                            GpuColorFrameUploadPlan::from_cpu_color_frame(
                                resources.ids.allocate()?,
                                &frame,
                                GpuColorFrameTextureFormat::Rgba32Float,
                                "heterogeneous-effect-cpu-frontier",
                            )
                        }
                        EffectColorDomain::AlphaMask => {
                            let frame = CpuAlphaMaskFrame::new(width, height, pixels);
                            GpuColorFrameUploadPlan::from_cpu_alpha_mask_frame(
                                resources.ids.allocate()?,
                                &frame,
                                "heterogeneous-effect-alpha-mask-frontier",
                            )
                        }
                        domain => {
                            return Err(
                                HeterogeneousGpuContinuationError::UnsupportedEffectDomain {
                                    domain,
                                },
                            );
                        }
                    }
                    .map_err(HeterogeneousGpuContinuationError::UploadPlan)?;
                    match resources.resource_pool {
                        Some(pool) => GpuColorFrameUploader::upload_with_pool(
                            resources.device,
                            resources.queue,
                            &upload_plan,
                            pool,
                        ),
                        None => GpuColorFrameUploader::upload(
                            resources.device,
                            resources.queue,
                            &upload_plan,
                        ),
                    }
                }
            };
            let uploaded_handle = uploaded.handle().clone();
            resources
                .table
                .insert(uploaded)
                .map_err(HeterogeneousGpuContinuationError::ResourceTable)?;
            uploaded_handles.insert(transfer.gpu_materialization(), uploaded_handle);
        }
        Ok::<(), HeterogeneousGpuContinuationError>(())
    })();
    if let Err(error) = upload_result {
        for handle in uploaded_handles.into_values() {
            let _ = resources.table.remove(handle.id());
        }
        return Err(error);
    }
    let (output, retained) = record_gpu_suffix(
        resources,
        &gpu_suffix,
        uploaded_handles,
        binding.frame_seed(),
        binding.working_color_space(),
        sampling,
    )?;
    Ok(HeterogeneousGpuRecordedContinuation {
        output,
        evidence: HeterogeneousGpuRecordedEvidence {
            batch_id,
            graph_fingerprint: binding.graph_fingerprint(),
            generation: binding.generation(),
            frame_extent: binding.frame_extent(),
            frame_seed: binding.frame_seed(),
            uploads: Arc::from(cpu_evidence.transfers()),
            output_signal: cpu_evidence.pending_output_token(),
            gpu_nodes: gpu_suffix.node_ids().into(),
            upload_bytes,
            peak_device_bytes: execution_plan.peak_device_bytes(),
            peak_device_materializations: execution_plan.peak_device_materializations(),
            recorded_device_bytes: inline_requirements
                .map_or(recorded_device.bytes, |demand| demand.device_bytes()),
            recorded_device_materializations: inline_requirements
                .map_or(recorded_device.materializations, |demand| {
                    demand.device_materializations()
                }),
        },
        retained_resources: RetainedGpuResources::new(
            retained,
            resources.resource_pool.map(Arc::clone),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        validation,
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        acquires,
    })
}

fn record_gpu_suffix(
    resources: &mut HeterogeneousGpuRecordResources<'_>,
    suffix: &PreparedHeterogeneousGpuSuffix,
    uploaded_handles: HashMap<
        mondrian_effects::EffectMaterializationId,
        crate::GpuColorFrameHandle,
    >,
    frame_seed: i64,
    working_color_space: WorkingColorSpace,
    sampling: mondrian_core::ImageSampling,
) -> Result<
    (
        crate::GpuColorFrameHandle,
        Vec<GpuColorFrameResource<GpuColorFrameWgpuResource>>,
    ),
    HeterogeneousGpuContinuationError,
> {
    let mut handles = uploaded_handles;
    let mut retained = Vec::new();
    let result = (|| {
        for step in suffix.steps() {
            match step {
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::PointChain { input, output, plan, .. },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_point_input_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_point_effect_pass(
                        resources.device,
                        resources.queue,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input_handle,
                        plan,
                        frame_seed,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::KeyMatte { input, output, producer, .. },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_key_matte_input_not_materialized",
                        },
                    )?;
                    let selection = resources.compositor.record_key_selection_pass(
                        resources.device,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        crate::gpu_compositor::KeySelectionInput::new(
                            input_handle,
                            producer,
                            working_color_space,
                        )?,
                    )?;
                    if handles.insert(*output, selection).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::Qualifier {
                        input, output, qualifier, ..
                    },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_qualifier_input_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_qualifier_pass(
                        resources.device,
                        resources.queue,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input_handle,
                        qualifier,
                        working_color_space,
                    )?;
                    retained.extend(record.scratch);
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::MatteFeather {
                        input, output, kernel, ..
                    },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_matte_feather_input_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_matte_feather_pass(
                        resources.device,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input_handle,
                        *kernel,
                    )?;
                    retained.extend(record.scratch);
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::MattePreview {
                        input, output, invert, ..
                    },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_matte_preview_input_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_matte_preview_pass(
                        resources.device,
                        resources.queue,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input_handle,
                        *invert,
                        working_color_space,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::Copy { input, output, .. },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_copy_input_not_materialized",
                        },
                    )?;
                    let output_handle = record_gpu_identity_copy(resources, input_handle)?;
                    if handles.insert(*output, output_handle).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::Blend {
                        base,
                        overlay,
                        output,
                        opacity,
                        blend_mode,
                        ..
                    },
                ) => {
                    let base_handle = handles.get(base).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_blend_base_not_materialized",
                        },
                    )?;
                    let overlay_handle = handles.get(overlay).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_blend_overlay_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_adjustment_blend_pass(
                        resources.device,
                        resources.queue,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        base_handle,
                        overlay_handle,
                        *opacity,
                        mondrian_effects::EffectPassBlendPolicy::Blend(*blend_mode),
                        frame_seed,
                        working_color_space,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::MultiInput {
                        inputs,
                        output,
                        opacity,
                        blend_mode,
                        ..
                    },
                ) => {
                    let input_handles = inputs
                        .iter()
                        .map(|input| {
                            handles.get(input).cloned().ok_or(
                                HeterogeneousGpuContinuationError::InvalidPlan {
                                    reason: "gpu_multi_input_not_materialized",
                                },
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let (output_handle, scratch) = record_gpu_multi_input(
                        resources,
                        &input_handles,
                        *opacity,
                        *blend_mode,
                        frame_seed,
                        working_color_space,
                    )?;
                    retained.extend(scratch);
                    if handles.insert(*output, output_handle).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::Mask {
                        input,
                        mask,
                        output,
                        invert,
                        mask_op,
                        ..
                    },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_mask_input_not_materialized",
                        },
                    )?;
                    let mask_handle = handles.get(mask).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_mask_matte_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_alpha_mask_pass(
                        resources.device,
                        resources.queue,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input_handle,
                        mask_handle,
                        *invert,
                        *mask_op,
                        working_color_space,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::FillMatte {
                        input, mask, output, pass, ..
                    }
                    | PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::SetMatte {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::DisplacementMap {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::GlassMap {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::VectorBlurMap {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::CameraLensBlurMap {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::DataPlane {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::SurfaceProjection {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    }
                    | PreparedHeterogeneousGpuDispatch::LightingEffectsMap {
                        input,
                        auxiliary: mask,
                        output,
                        pass,
                        ..
                    },
                ) => {
                    let input_handle = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_auxiliary_primary_not_materialized",
                        },
                    )?;
                    let mask_handle = handles.get(mask).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_auxiliary_source_not_materialized",
                        },
                    )?;
                    let output_handle = resources.compositor.record_graph_auxiliary_pass(
                        resources.device,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input_handle,
                        mask_handle,
                        pass,
                        working_color_space,
                        sampling,
                        sampling,
                    )?;
                    if handles.insert(*output, output_handle).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::MaskCombine {
                        left,
                        right,
                        output,
                        mask_op,
                        ..
                    },
                ) => {
                    let left_handle = handles.get(left).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_mask_combine_left_not_materialized",
                        },
                    )?;
                    let right_handle = handles.get(right).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_mask_combine_right_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_alpha_mask_combine_with_mode(
                        resources.device,
                        resources.queue,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        left_handle,
                        right_handle,
                        *mask_op,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::MatteMix {
                        base,
                        graded,
                        matte,
                        amount,
                        output,
                        ..
                    },
                ) => {
                    let base_handle = handles.get(base).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_matte_mix_base_not_materialized",
                        },
                    )?;
                    let graded_handle = handles.get(graded).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_matte_mix_graded_not_materialized",
                        },
                    )?;
                    let matte_handle = handles.get(matte).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_matte_mix_matte_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_weighted_matte_mix_pass(
                        resources.device,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        base_handle,
                        graded_handle,
                        matte_handle,
                        *amount,
                        working_color_space,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::GrainSampleBoxes {
                        input, boxes, output, ..
                    },
                ) => {
                    let input = handles.get(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_grain_sample_source_not_materialized",
                        },
                    )?;
                    let record = resources.compositor.record_grain_sample_boxes_pass(
                        resources.device,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        input,
                        boxes,
                        working_color_space,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
                PreparedHeterogeneousGpuStep::Release { materialization, .. } => {
                    let handle = handles.remove(materialization).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_release_materialization_missing",
                        },
                    )?;
                    let resource = resources
                        .table
                        .take(&handle)
                        .map_err(HeterogeneousGpuContinuationError::ResourceTable)?;
                    retained.push(resource);
                }
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::PreviewWindow {
                        original,
                        processed,
                        window,
                        output,
                        ..
                    },
                ) => {
                    let get = |id| {
                        handles.get(id).ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_preview_window_source_not_materialized",
                        })
                    };
                    let record = resources.compositor.record_preview_window_pass(
                        resources.device,
                        resources.encoder,
                        resources.ids,
                        resources.table,
                        resources.resource_pool.map(Arc::as_ref),
                        get(original)?,
                        get(processed)?,
                        *window,
                        sampling,
                        working_color_space,
                    )?;
                    if handles.insert(*output, record.output).is_some() {
                        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_dispatch_replaced_materialization",
                        });
                    }
                }
            }
        }
        let output = handles.remove(&suffix.output_materialization()).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_output_not_materialized",
            },
        )?;
        if !handles.is_empty() {
            return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_suffix_left_unreleased_materializations",
            });
        }
        Ok(output)
    })();
    match result {
        Ok(output) => Ok((output, retained)),
        Err(error) => {
            for handle in handles.into_values() {
                if let Some(resource) = resources.table.remove(handle.id()) {
                    retained.push(resource);
                }
            }
            drop(retained);
            Err(error)
        }
    }
}

fn record_gpu_identity_copy(
    resources: &mut HeterogeneousGpuRecordResources<'_>,
    input: &crate::GpuColorFrameHandle,
) -> Result<crate::GpuColorFrameHandle, HeterogeneousGpuContinuationError> {
    let output = crate::GpuColorFrameHandle::new(
        resources.ids.allocate()?,
        input.descriptor(),
        input.texture_format(),
        "heterogeneous GPU identity copy",
    )?;
    let allocation = GpuColorFrameAllocationPlan::for_handle(output.clone());
    let output_resource = match resources.resource_pool {
        Some(pool) => pool.acquire(resources.device, &allocation),
        None => GpuColorFrameUploader::allocate(resources.device, &allocation),
    };
    {
        let input_resource = resources
            .table
            .get(input)
            .map_err(HeterogeneousGpuContinuationError::ResourceTable)?;
        resources.encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &input_resource.resource().texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &output_resource.resource().texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            allocation.extent,
        );
    }
    if resources
        .table
        .insert(output_resource)
        .map_err(HeterogeneousGpuContinuationError::ResourceTable)?
        .is_some()
    {
        let _ = resources.table.remove(output.id());
        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "gpu_copy_replaced_existing_resource",
        });
    }
    Ok(output)
}

fn record_gpu_multi_input(
    resources: &mut HeterogeneousGpuRecordResources<'_>,
    inputs: &[crate::GpuColorFrameHandle],
    opacity: f32,
    blend_mode: mondrian_core::BlendMode,
    frame_seed: i64,
    working_color_space: WorkingColorSpace,
) -> Result<
    (
        crate::GpuColorFrameHandle,
        Vec<GpuColorFrameResource<GpuColorFrameWgpuResource>>,
    ),
    HeterogeneousGpuContinuationError,
> {
    let Some((base, overlays)) = inputs.split_first() else {
        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "gpu_multi_input_is_empty",
        });
    };
    if overlays.is_empty() {
        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "gpu_multi_input_requires_two_inputs",
        });
    }

    let mut current = base.clone();
    let mut produced = Vec::with_capacity(overlays.len());
    for overlay in overlays {
        let record = match resources.compositor.record_adjustment_blend_pass(
            resources.device,
            resources.queue,
            resources.encoder,
            resources.ids,
            resources.table,
            resources.resource_pool.map(Arc::as_ref),
            &current,
            overlay,
            opacity,
            mondrian_effects::EffectPassBlendPolicy::Blend(blend_mode),
            frame_seed,
            working_color_space,
        ) {
            Ok(record) => record,
            Err(error) => {
                remove_private_gpu_outputs(resources.table, &produced);
                return Err(error.into());
            }
        };
        current = record.output.clone();
        produced.push(record.output);
    }

    let output = produced.pop().ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
        reason: "gpu_multi_input_produced_no_output",
    })?;
    let mut scratch = Vec::with_capacity(produced.len());
    for (index, handle) in produced.iter().enumerate() {
        match resources.table.take(handle) {
            Ok(resource) => scratch.push(resource),
            Err(error) => {
                remove_private_gpu_outputs(resources.table, &produced[index + 1..]);
                let _ = resources.table.remove(output.id());
                return Err(HeterogeneousGpuContinuationError::ResourceTable(error));
            }
        }
    }
    Ok((output, scratch))
}

fn remove_private_gpu_outputs(
    table: &mut GpuColorFrameResourceTable<GpuColorFrameWgpuResource>,
    handles: &[crate::GpuColorFrameHandle],
) {
    for handle in handles {
        let _ = table.remove(handle.id());
    }
}

/// Owned renderer Module for offline submit, exact wait, and CPU readback.
///
/// Export can retain one instance per job and Preview/Headless can use the
/// lower-level recording Interface when it must share an encoder/table.
pub struct HeterogeneousGpuContinuationRuntime {
    context: Arc<GpuContext>,
    compositor: GpuFrameCompositor,
    ids: GpuColorFrameIdAllocator,
    table: GpuColorFrameResourceTable<GpuColorFrameWgpuResource>,
    resource_pool: Arc<GpuColorFrameWgpuResourcePool>,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    device_frontier: Option<DeviceFrontierAdmission>,
    poisoned: bool,
}

/// Owns one pending or completed read mapping until every mapped view has been
/// dropped. Dropping the lease also cancels a still-pending mapping request, so
/// no terminal path can leave a buffer mapped across later queue submission.
struct HeterogeneousGpuReadbackMapLease<'a> {
    buffer: &'a wgpu::Buffer,
}

impl<'a> HeterogeneousGpuReadbackMapLease<'a> {
    fn new(buffer: &'a wgpu::Buffer) -> Self {
        Self { buffer }
    }
}

impl Drop for HeterogeneousGpuReadbackMapLease<'_> {
    fn drop(&mut self) {
        self.buffer.unmap();
    }
}

impl HeterogeneousGpuContinuationRuntime {
    /// Construct a job-local runtime over a caller-selected GPU context.
    pub fn new(
        context: Arc<GpuContext>,
        resource_pool_options: GpuColorFrameWgpuResourcePoolOptions,
    ) -> Result<Self, HeterogeneousGpuContinuationError> {
        Self::with_resource_pool(
            context,
            Arc::new(GpuColorFrameWgpuResourcePool::new(resource_pool_options)),
        )
    }

    /// Construct a job-local runtime that shares an existing renderer texture
    /// pool with other attempt-local GPU paths.
    pub fn with_resource_pool(
        context: Arc<GpuContext>,
        resource_pool: Arc<GpuColorFrameWgpuResourcePool>,
    ) -> Result<Self, HeterogeneousGpuContinuationError> {
        let compositor = GpuFrameCompositor::new(&context.device)
            .map_err(HeterogeneousGpuContinuationError::CompositorCreate)?;
        let ids = GpuColorFrameIdAllocator::new(1)?;
        Ok(Self {
            context,
            compositor,
            ids,
            table: GpuColorFrameResourceTable::new(),
            resource_pool,
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            device_frontier: None,
            poisoned: false,
        })
    }

    /// Whether submitted work failed without complete reusable-resource
    /// evidence. A poisoned runtime rejects every later frame.
    pub const fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Execute one frozen temporal schedule on this runtime's device.
    ///
    /// This shares the allocator, resource table and texture pool with every
    /// other pass this runtime records, so a time-expanded graph and the ordinary
    /// continuation path can never disagree about resource ownership.
    pub fn execute_temporal_schedule(
        &mut self,
        schedule: &mondrian_effects::PreparedEffectTemporalGpuExecution,
        frames: &mut dyn mondrian_effects::EffectTemporalFrameProvider,
        auxiliary: &mut dyn mondrian_effects::EffectTemporalAuxiliaryProvider,
        working_color_space: WorkingColorSpace,
        deadline: Instant,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<
        crate::temporal_gpu::TemporalGpuExecution,
        crate::temporal_gpu::TemporalGpuExecutionError,
    > {
        if self.poisoned {
            return Err(crate::temporal_gpu::TemporalGpuExecutionError::RuntimePoisoned);
        }
        crate::temporal_gpu::execute_temporal_schedule(
            self.temporal_gpu_device(),
            schedule,
            frames,
            auxiliary,
            working_color_space,
            deadline,
            cancellation,
        )
    }

    /// Borrow this runtime's device state for one temporal schedule.
    pub(crate) fn temporal_gpu_device(&mut self) -> crate::temporal_gpu::TemporalGpuDevice<'_> {
        crate::temporal_gpu::TemporalGpuDevice {
            device: &self.context.device,
            queue: &self.context.queue,
            compositor: &self.compositor,
            ids: &mut self.ids,
            table: &mut self.table,
            resource_pool: &self.resource_pool,
        }
    }

    /// Execute upload plus exact GPU suffix, wait for that submission, and
    /// read the working Float32 output back to CPU.
    ///
    /// `deadline` is one non-renewing monotonic bound for submission completion
    /// and readback mapping. Cancellation or deadline expiry before submission
    /// rolls the candidate back. Once submitted, a terminal wait failure
    /// abandons rather than reuses resources whose completion is unproved and
    /// poisons this job-local runtime.
    pub fn execute_to_cpu(
        &mut self,
        request: HeterogeneousGpuContinuationRequest,
        completion: PreparedHeterogeneousCpuCompletion,
        cancellation: &ExecutionCancellationToken,
        deadline: Instant,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<HeterogeneousGpuCompletedFrame, HeterogeneousGpuContinuationError> {
        if self.poisoned {
            return Err(HeterogeneousGpuContinuationError::RuntimePoisoned);
        }
        validate_gpu_readback_sampling(&completion, sampling)?;
        if let Some(error) =
            heterogeneous_gpu_execution_stop(cancellation.is_canceled(), Instant::now(), deadline)
        {
            return Err(error);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        if let Some(admission) = &self.device_frontier {
            admission
                .poll_retirement()
                .map_err(HeterogeneousGpuContinuationError::DeviceFrontier)?;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        if self.device_frontier.is_none()
            && completion.boundary_values().iter().any(|value| value.device_frame().is_some())
        {
            self.device_frontier = Some(
                DeviceFrontierAdmission::new(&self.context.device, &self.context.queue)
                    .map_err(HeterogeneousGpuContinuationError::DeviceFrontier)?,
            );
        }
        let mut encoder =
            self.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("heterogeneous-effect-continuation"),
            });
        let recorded_result = {
            let mut resources = HeterogeneousGpuRecordResources::new(
                &self.context.device,
                &self.context.queue,
                &mut encoder,
                &mut self.ids,
                &mut self.table,
                &self.compositor,
                Some(&self.resource_pool),
            );
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            {
                resources.device_frontier = self
                    .device_frontier
                    .as_mut()
                    .map(|admission| (admission, cancellation, deadline));
            }
            resources.record(request, completion)
        };
        let recorded = match recorded_result {
            Ok(recorded) => recorded,
            Err(error) => {
                self.compositor.clear_frame_resources();
                return Err(error);
            }
        };
        let output_id = recorded.output().id();
        let readback_plan =
            match GpuColorFrameReadbackPlan::encoded_rgba32float(recorded.output().clone())
                .map_err(HeterogeneousGpuContinuationError::Readback)
            {
                Ok(plan) => plan,
                Err(error) => {
                    self.rollback_before_submission(output_id);
                    drop(recorded);
                    return Err(error);
                }
            };
        if let Err(error) = enforce_resource_grant(
            HeterogeneousGpuResourceKind::ReadbackBytes,
            readback_plan.buffer_size,
            request.grant().max_readback_bytes(),
        ) {
            self.rollback_before_submission(output_id);
            drop(recorded);
            return Err(error);
        }
        let readback_result = self
            .table
            .get(recorded.output())
            .map_err(HeterogeneousGpuContinuationError::ResourceTable)
            .and_then(|output_resource| {
                GpuColorFrameReadback::record_copy(
                    &self.context.device,
                    &mut encoder,
                    &readback_plan,
                    output_resource,
                )
                .map_err(HeterogeneousGpuContinuationError::Readback)
            });
        let readback = match readback_result {
            Ok(readback) => readback,
            Err(error) => {
                self.rollback_before_submission(output_id);
                drop(recorded);
                return Err(error);
            }
        };
        if let Some(error) =
            heterogeneous_gpu_execution_stop(cancellation.is_canceled(), Instant::now(), deadline)
        {
            self.rollback_before_submission(output_id);
            drop(recorded);
            return Err(error);
        }
        let submission = self.context.queue.submit(std::iter::once(encoder.finish()));
        let submitted = recorded.bind_renderer_owned_submission(submission);
        let submission_index = submitted.evidence().submission_index().clone();
        let slice = readback.slice(..);
        let (sender, receiver) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        let map_lease = HeterogeneousGpuReadbackMapLease::new(&readback);
        let map_result = loop {
            match receiver.try_recv() {
                Ok(result) => {
                    break result.map_err(|error| HeterogeneousGpuContinuationError::MapFailed {
                        reason: error.to_string(),
                    });
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    break Err(HeterogeneousGpuContinuationError::MapCallbackDropped);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }

            let poll_timeout = match heterogeneous_gpu_poll_timeout(
                cancellation.is_canceled(),
                Instant::now(),
                deadline,
            ) {
                Ok(timeout) => timeout,
                Err(error) => {
                    drop(map_lease);
                    drop(submitted);
                    self.poison_after_submission(output_id, false);
                    return Err(error);
                }
            };
            match self.context.device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission_index.clone()),
                timeout: Some(poll_timeout),
            }) {
                Ok(_) | Err(wgpu::PollError::Timeout) => {}
                Err(error) => {
                    drop(map_lease);
                    drop(submitted);
                    self.poison_after_submission(output_id, false);
                    return Err(HeterogeneousGpuContinuationError::DevicePoll {
                        reason: error.to_string(),
                    });
                }
            }
        };
        if let Err(error) = map_result {
            drop(map_lease);
            drop(submitted);
            self.poison_after_submission(output_id, false);
            return Err(error);
        }

        // A successful MAP_READ callback for this copy destination is stronger
        // than recording evidence: the exact submission has completed and its
        // output/upload resources may now become reusable.
        let mut completed = match submitted.complete_after_observed_submission() {
            Ok(completed) => completed,
            Err(error) => {
                self.release_output(output_id);
                self.compositor.clear_frame_resources();
                return Err(error);
            }
        };
        let mapped = match slice.get_mapped_range() {
            Ok(mapped) => mapped,
            Err(error) => {
                drop(map_lease);
                drop(completed);
                self.poison_after_submission(output_id, true);
                return Err(HeterogeneousGpuContinuationError::MapFailed {
                    reason: error.to_string(),
                });
            }
        };
        let components_result = readback_plan
            .unpack_mapped_rgba32float(&mapped)
            .map_err(HeterogeneousGpuContinuationError::Readback);
        drop(mapped);
        drop(map_lease);
        if let Some(error) =
            heterogeneous_gpu_execution_stop(cancellation.is_canceled(), Instant::now(), deadline)
        {
            drop(completed);
            self.release_output(output_id);
            self.compositor.clear_frame_resources();
            return Err(error);
        }
        let components = match components_result {
            Ok(components) => components,
            Err(error) => {
                drop(completed);
                self.poison_after_submission(output_id, true);
                return Err(error);
            }
        };
        let binding = request.binding();
        let admitted = match admit_gpu_readback_frame(
            components,
            binding.frame_extent(),
            completed.output.descriptor().alpha,
            sampling,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                drop(completed);
                if matches!(
                    &error,
                    HeterogeneousGpuContinuationError::FrameContract(_)
                        | HeterogeneousGpuContinuationError::ReadbackAllocationUnavailable { .. }
                ) {
                    // Completion has been proved: these healthy resources may be
                    // reused even though their image cannot be published.
                    self.release_output(output_id);
                    self.compositor.clear_frame_resources();
                } else {
                    self.poison_after_submission(output_id, true);
                }
                return Err(error);
            }
        };
        let (extent, format, sampling, pixels) = admitted.into_parts();
        completed.evidence.readback_bytes = Some(readback_plan.buffer_size);
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling,
            alpha: format.alpha(),
            width: extent.width(),
            height: extent.height(),
            color_space: binding.working_color_space(),
            data: pixels,
        });
        let evidence = completed.evidence.clone();
        self.release_output(completed.output.id());
        drop(completed);
        self.compositor.clear_frame_resources();
        Ok(HeterogeneousGpuCompletedFrame { frame, evidence })
    }

    fn rollback_before_submission(&mut self, output: crate::GpuColorFrameId) {
        self.release_output(output);
        self.compositor.clear_frame_resources();
    }

    fn poison_after_submission(&mut self, output: crate::GpuColorFrameId, completed: bool) {
        if let Some(resource) = self.table.remove(output)
            && completed
        {
            self.resource_pool.release(resource);
        }
        self.resource_pool.clear();
        self.compositor.clear_frame_resources();
        self.poisoned = true;
    }

    fn release_output(&mut self, output: crate::GpuColorFrameId) {
        if let Some(resource) = self.table.remove(output) {
            self.resource_pool.release(resource);
        }
    }
}

fn heterogeneous_gpu_execution_stop(
    canceled: bool,
    now: Instant,
    deadline: Instant,
) -> Option<HeterogeneousGpuContinuationError> {
    if canceled {
        Some(HeterogeneousGpuContinuationError::Canceled)
    } else if now >= deadline {
        Some(HeterogeneousGpuContinuationError::DeadlineExceeded)
    } else {
        None
    }
}

fn heterogeneous_gpu_poll_timeout(
    canceled: bool,
    now: Instant,
    deadline: Instant,
) -> Result<Duration, HeterogeneousGpuContinuationError> {
    if let Some(error) = heterogeneous_gpu_execution_stop(canceled, now, deadline) {
        return Err(error);
    }
    let remaining = deadline.saturating_duration_since(now);
    let timeout = remaining.min(HETEROGENEOUS_GPU_WAIT_SLICE);
    if timeout.is_zero() {
        Err(HeterogeneousGpuContinuationError::DeadlineExceeded)
    } else {
        Ok(timeout)
    }
}

fn validate_completion(
    request: HeterogeneousGpuContinuationRequest,
    completion: &PreparedHeterogeneousCpuCompletion,
) -> Result<(), HeterogeneousGpuContinuationError> {
    let binding = request.binding();
    let evidence = completion.evidence();
    let plan = completion.execution_plan();
    let gpu_suffix = completion.gpu_suffix();
    require_binding(
        binding.graph_fingerprint() == evidence.graph_fingerprint(),
        "graph_fingerprint",
    )?;
    require_binding(binding.generation() == evidence.generation(), "generation")?;
    require_binding(
        binding.frame_extent() == evidence.frame_extent(),
        "frame_extent",
    )?;
    require_binding(binding.frame_seed() == evidence.frame_seed(), "frame_seed")?;
    require_binding(
        binding.working_color_space() == evidence.working_color_space(),
        "working_color_space",
    )?;
    require_plan(
        plan.graph_fingerprint() == evidence.graph_fingerprint(),
        "execution_plan_graph_fingerprint",
    )?;
    require_plan(
        plan.frame_extent() == evidence.frame_extent(),
        "execution_plan_frame_extent",
    )?;
    require_plan(
        plan.output_materialization() == gpu_suffix.output_materialization(),
        "gpu_output_materialization",
    )?;
    require_plan(
        !evidence.completed_cpu_nodes().is_empty(),
        "empty_cpu_prefix",
    )?;
    let expected_pixels = u64::from(binding.frame_extent().width())
        .checked_mul(u64::from(binding.frame_extent().height()))
        .ok_or(HeterogeneousGpuContinuationError::InvalidPlan { reason: "pixel_count_overflow" })?;
    require_plan(
        completion.boundary_values().len() == evidence.transfers().len()
            && completion.boundary_values().iter().zip(evidence.transfers()).all(
                |(boundary, transfer)| {
                    boundary.transfer() == *transfer
                        && boundary.extent() == binding.frame_extent()
                        && boundary.cpu_frame().is_none_or(|frame| {
                            u64::try_from(frame.pixels().len()) == Ok(expected_pixels)
                        })
                        && boundary
                            .device_frame()
                            .is_none_or(|frame| frame.request().transfer() == *transfer)
                },
            ),
        "cpu_frontier_values",
    )?;
    let upload_bytes =
        expected_pixels
            .checked_mul(16)
            .ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "upload_byte_count_overflow",
            })?;
    let aggregate_upload_bytes = upload_bytes
        .checked_mul(u64::try_from(evidence.transfers().len()).map_err(|_| {
            HeterogeneousGpuContinuationError::InvalidPlan { reason: "transfer_count_conversion" }
        })?)
        .ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "aggregate_upload_byte_count_overflow",
        })?;
    require_plan(
        plan.transfer_bytes() == aggregate_upload_bytes,
        "transfer_byte_count",
    )?;
    let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(plan, gpu_suffix)?;
    require_plan(
        requirements.upload_bytes() == aggregate_upload_bytes,
        "upload_requirement_bytes",
    )?;
    requirements.validate(request.grant())?;
    validate_token_chain(plan.steps(), evidence, gpu_suffix)?;
    validate_gpu_suffix_schedule(plan, evidence, gpu_suffix)
}

struct GpuRecordingDeviceDemand {
    bytes: u64,
    materializations: u64,
}

fn gpu_recording_device_demand(
    plan: &mondrian_effects::CompiledEffectValueExecutionPlan,
    suffix: &PreparedHeterogeneousGpuSuffix,
) -> Result<GpuRecordingDeviceDemand, HeterogeneousGpuContinuationError> {
    let mut bytes = 0_u64;
    let mut materializations = 0_u64;
    for input in suffix.input_materializations() {
        let input =
            plan.materialization(*input)
                .ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "gpu_input_materialization_missing",
                })?;
        bytes = bytes.checked_add(input.bytes()).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_recording_byte_count_overflow",
            },
        )?;
        materializations = materializations.checked_add(1).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_recording_materialization_count_overflow",
            },
        )?;
    }
    let mut outputs = HashSet::new();
    for step in suffix.steps() {
        let PreparedHeterogeneousGpuStep::Dispatch(dispatch) = step else {
            continue;
        };
        let output = dispatch.output();
        if !outputs.insert(output) {
            return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_output_materialization_reused",
            });
        }
        let materialization =
            plan.materialization(output)
                .ok_or(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "gpu_output_materialization_missing",
                })?;
        let physical_outputs = match dispatch {
            PreparedHeterogeneousGpuDispatch::MultiInput { inputs, .. } => {
                let passes = inputs.len().checked_sub(1).filter(|passes| *passes > 0).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_multi_input_requires_two_inputs",
                    },
                )?;
                u64::try_from(passes).map_err(|_| {
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_recording_materialization_count_overflow",
                    }
                })?
            }
            PreparedHeterogeneousGpuDispatch::KeyMatte { producer, .. } => {
                // The typed matte owns one output texture. Internal reduction
                // dispatches share private scalar buffers within this node.
                let extent = plan.frame_extent();
                let size = [extent.width(), extent.height()];
                if let mondrian_effects::GpuMatteSelection::QualifierKeyer(keyer) = producer
                    && !crate::spatial_pass_gpu::qualifier_keyer::fits(
                        keyer,
                        size,
                        &wgpu::Limits::default(),
                    )
                {
                    return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_keyer_storage_binding_limit",
                    });
                }
                let scratch = producer.scratch_bytes(u64::from(size[0]) * u64::from(size[1]));
                bytes = bytes.checked_add(scratch).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_recording_byte_count_overflow",
                    },
                )?;
                1
            }
            PreparedHeterogeneousGpuDispatch::Qualifier { qualifier, .. } => {
                u64::from(qualifier.gpu_pass_count())
            }
            PreparedHeterogeneousGpuDispatch::MatteFeather { .. } => 2,
            PreparedHeterogeneousGpuDispatch::PointChain { .. }
            | PreparedHeterogeneousGpuDispatch::MattePreview { .. }
            | PreparedHeterogeneousGpuDispatch::Copy { .. }
            | PreparedHeterogeneousGpuDispatch::Blend { .. }
            | PreparedHeterogeneousGpuDispatch::Mask { .. }
            | PreparedHeterogeneousGpuDispatch::FillMatte { .. }
            | PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer { .. }
            | PreparedHeterogeneousGpuDispatch::SetMatte { .. }
            | PreparedHeterogeneousGpuDispatch::DisplacementMap { .. }
            | PreparedHeterogeneousGpuDispatch::GlassMap { .. }
            | PreparedHeterogeneousGpuDispatch::VectorBlurMap { .. }
            | PreparedHeterogeneousGpuDispatch::CameraLensBlurMap { .. }
            | PreparedHeterogeneousGpuDispatch::DataPlane { .. }
            | PreparedHeterogeneousGpuDispatch::SurfaceProjection { .. }
            | PreparedHeterogeneousGpuDispatch::LightingEffectsMap { .. }
            | PreparedHeterogeneousGpuDispatch::MaskCombine { .. }
            | PreparedHeterogeneousGpuDispatch::MatteMix { .. }
            | PreparedHeterogeneousGpuDispatch::PreviewWindow { .. }
            | PreparedHeterogeneousGpuDispatch::GrainSampleBoxes { .. } => 1,
        };
        let physical_bytes = materialization.bytes().checked_mul(physical_outputs).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_recording_byte_count_overflow",
            },
        )?;
        bytes = bytes.checked_add(physical_bytes).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_recording_byte_count_overflow",
            },
        )?;
        materializations = materializations.checked_add(physical_outputs).ok_or(
            HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "gpu_recording_materialization_count_overflow",
            },
        )?;
        if let PreparedHeterogeneousGpuDispatch::GlassMap { pass, .. } = dispatch {
            let mondrian_effects::EffectGpuSpatialPass::Glass { grade, lighting, .. } = pass else {
                return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "gpu_glass_dispatch_pass_mismatch",
                });
            };
            let light_count = if grade.uses_composition_lights() {
                lighting.as_ref().map_or(0, |lights| lights.light_count())
            } else {
                1
            };
            let (scratch, planes) =
                crate::glass_gpu::GlassGpuPlan::recording_bound(plan.frame_extent(), light_count);
            bytes = bytes.saturating_add(scratch);
            materializations = materializations.saturating_add(planes);
        }
        if matches!(
            dispatch,
            PreparedHeterogeneousGpuDispatch::VectorBlurMap { .. }
        ) {
            let (scratch, planes) =
                crate::glass_gpu::GlassGpuPlan::recording_bound(plan.frame_extent(), 0);
            bytes = bytes.saturating_add(scratch);
            materializations = materializations.saturating_add(planes);
        }
        if let PreparedHeterogeneousGpuDispatch::DataPlane { pass, .. } = dispatch {
            let mondrian_effects::EffectGpuSpatialPass::DataMatte { grade, .. } = pass else {
                return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "gpu_data_plane_dispatch_pass_mismatch",
                });
            };
            let budget =
                crate::data_plane_gpu::plan(*grade, plan.frame_extent()).map_err(|error| {
                    GpuCompositeError::SpatialChainFailed {
                        pass: pass.name(),
                        detail: error.to_string(),
                    }
                })?;
            bytes = bytes.saturating_add(budget.scratch_bytes);
            materializations = materializations.saturating_add(u64::from(budget.private_textures));
        }
        if let PreparedHeterogeneousGpuDispatch::CameraLensBlurMap { pass, .. } = dispatch {
            let mondrian_effects::EffectGpuSpatialPass::CameraLensBlur { grade, .. } = pass else {
                return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "gpu_camera_lens_blur_dispatch_pass_mismatch",
                });
            };
            let budget = crate::camera_lens_blur_gpu::LensBlurGpuBudget::for_grade(
                **grade,
                plan.frame_extent(),
                &wgpu::Limits::default(),
            )
            .map_err(|error| GpuCompositeError::SpatialChainFailed {
                pass: pass.name(),
                detail: error.to_string(),
            })?;
            bytes = bytes.saturating_add(budget.scratch_bytes);
            materializations = materializations.saturating_add(1);
        }
    }
    Ok(GpuRecordingDeviceDemand { bytes, materializations })
}

fn validate_token_chain(
    steps: &[EffectGraphExecutionStep],
    evidence: &HeterogeneousCpuCompletionEvidence,
    gpu_suffix: &PreparedHeterogeneousGpuSuffix,
) -> Result<(), HeterogeneousGpuContinuationError> {
    let mut cpu_nodes = Vec::new();
    let mut gpu_nodes = Vec::new();
    let mut transfer_count = 0_usize;
    let mut entered_gpu = false;
    let mut cpu_lane = None;
    let mut gpu_lane = None;
    for step in steps {
        match step {
            EffectGraphExecutionStep::Dispatch {
                node,
                lane,
                backend: EffectProcessingBackend::Cpu,
                precision,
                signal,
                ..
            } => {
                require_plan(!entered_gpu, "cpu_dispatch_after_gpu")?;
                require_plan(
                    *precision == EffectWorkingPrecision::Float32,
                    "cpu_dispatch_precision",
                )?;
                require_plan(
                    cpu_lane.is_none_or(|expected| expected == *lane),
                    "cpu_dispatch_lane",
                )?;
                cpu_lane = Some(*lane);
                cpu_nodes.push(*node);
                let _ = signal;
            }
            EffectGraphExecutionStep::Transfer {
                input,
                output,
                from,
                to,
                wait,
                signal,
                alpha_admission,
                ..
            } => {
                let transfer = evidence.transfers().get(transfer_count).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "transfer_evidence_missing",
                    },
                )?;
                require_plan(
                    *input == transfer.cpu_materialization()
                        && *output == transfer.gpu_materialization()
                        && *wait == transfer.completed_cpu_token(),
                    "transfer_wait_token",
                )?;
                require_plan(
                    *signal == transfer.pending_gpu_input_token(),
                    "transfer_signal_token",
                )?;
                require_plan(
                    from.format() == transfer.source_format()
                        && to.format().exact_format() == Some(transfer.format())
                        && *alpha_admission == transfer.alpha_admission()
                        && transfer.format().precision() == EffectWorkingPrecision::Float32,
                    "transfer_format",
                )?;
                require_plan(
                    matches!(
                        transfer.format().domain(),
                        EffectColorDomain::SceneLinearRgb | EffectColorDomain::AlphaMask
                    ),
                    "transfer_domain",
                )?;
                require_plan(cpu_lane == Some(from.lane()), "transfer_cpu_lane")?;
                require_plan(
                    gpu_suffix.input_materializations().get(transfer_count) == Some(output),
                    "transfer_gpu_materialization",
                )?;
                transfer_count = transfer_count.checked_add(1).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "transfer_count_overflow",
                    },
                )?;
                require_plan(
                    gpu_lane.is_none_or(|expected| expected == to.lane()),
                    "transfer_gpu_lane",
                )?;
                gpu_lane = Some(to.lane());
            }
            EffectGraphExecutionStep::Dispatch {
                node,
                lane,
                backend: EffectProcessingBackend::Gpu,
                precision,
                ..
            } => {
                require_plan(transfer_count > 0, "gpu_dispatch_before_transfer")?;
                entered_gpu = true;
                require_plan(
                    *precision == EffectWorkingPrecision::Float32,
                    "gpu_dispatch_precision",
                )?;
                require_plan(gpu_lane == Some(*lane), "gpu_dispatch_lane")?;
                gpu_nodes.push(*node);
            }
            EffectGraphExecutionStep::Dispatch { .. } => {
                return Err(HeterogeneousGpuContinuationError::InvalidPlan {
                    reason: "external_dispatch_in_cpu_gpu_tracer",
                });
            }
            EffectGraphExecutionStep::Release { .. } => {}
        }
    }
    require_plan(
        transfer_count == evidence.transfers().len()
            && transfer_count == gpu_suffix.input_materializations().len(),
        "cpu_to_gpu_transfer_count",
    )?;
    require_plan(
        cpu_nodes == evidence.completed_cpu_nodes(),
        "completed_cpu_node_order",
    )?;
    require_plan(gpu_nodes == gpu_suffix.node_ids(), "gpu_suffix_node_order")?;
    let output_token = steps
        .iter()
        .filter_map(|step| match step {
            EffectGraphExecutionStep::Dispatch { signal, .. }
            | EffectGraphExecutionStep::Transfer { signal, .. } => Some(*signal),
            EffectGraphExecutionStep::Release { .. } => None,
        })
        .next_back();
    require_plan(
        output_token == Some(evidence.pending_output_token()),
        "output_completion_token",
    )?;
    Ok(())
}

fn validate_gpu_suffix_schedule(
    plan: &mondrian_effects::CompiledEffectValueExecutionPlan,
    evidence: &HeterogeneousCpuCompletionEvidence,
    suffix: &PreparedHeterogeneousGpuSuffix,
) -> Result<(), HeterogeneousGpuContinuationError> {
    let mut live = suffix.input_materializations().iter().copied().collect::<HashSet<_>>();
    let mut completed = evidence
        .transfers()
        .iter()
        .map(|transfer| transfer.pending_gpu_input_token())
        .collect::<HashSet<_>>();
    require_plan(
        live.len() == suffix.input_materializations().len()
            && completed.len() == evidence.transfers().len(),
        "gpu_frontier_identity_reused",
    )?;
    let mut nodes = Vec::new();
    for step in suffix.steps() {
        match step {
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::PointChain {
                    nodes: dispatch_nodes,
                    input,
                    output,
                    waits,
                    signal,
                    plan: point_plan,
                },
            ) => {
                require_plan(live.contains(input), "gpu_point_input_not_live")?;
                require_plan(
                    waits.len() == 1 && completed.contains(&waits[0]),
                    "gpu_point_wait_not_completed",
                )?;
                let input_value = plan.materialization(*input).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_point_input_materialization_missing",
                    },
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_point_output_materialization_missing",
                    },
                )?;
                require_plan(
                    input_value.completion() == waits[0]
                        && output_value.completion() == *signal
                        && input_value.value() == point_plan.source_value()
                        && output_value.value() == point_plan.output_value(),
                    "gpu_point_value_or_token_mismatch",
                )?;
                require_plan(
                    point_plan.graph_fingerprint() == evidence.graph_fingerprint(),
                    "gpu_point_graph_fingerprint",
                )?;
                if point_plan.processing_domain() != EffectColorDomain::SceneLinearRgb {
                    return Err(HeterogeneousGpuContinuationError::UnsupportedEffectDomain {
                        domain: point_plan.processing_domain(),
                    });
                }
                require_plan(
                    point_plan.node_ids() == dispatch_nodes.as_ref(),
                    "gpu_point_node_identity",
                )?;
                require_plan(live.insert(*output), "gpu_point_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_point_signal_reused")?;
                nodes.extend(dispatch_nodes.iter().copied());
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::Qualifier {
                    node,
                    input,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::KeyMatte {
                    node,
                    input,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(live.contains(input), "gpu_qualifier_input_not_live")?;
                require_plan(
                    waits.len() == 1 && completed.contains(&waits[0]),
                    "gpu_qualifier_wait_not_completed",
                )?;
                let input_value = plan.materialization(*input).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_qualifier_input_materialization_missing",
                    },
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_qualifier_output_materialization_missing",
                    },
                )?;
                let scene_linear = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let alpha_mask = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::AlphaMask,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                require_plan(
                    input_value.completion() == waits[0]
                        && output_value.completion() == *signal
                        && output_value.value() == *node
                        && input_value.residency().format().exact_format() == Some(scene_linear)
                        && output_value.residency().format().exact_format() == Some(alpha_mask),
                    "gpu_qualifier_value_domain_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_qualifier_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_qualifier_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::MattePreview {
                    node,
                    input,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::MatteFeather {
                    node,
                    input,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(live.contains(input), "gpu_matte_input_not_live")?;
                require_plan(
                    waits.len() == 1 && completed.contains(&waits[0]),
                    "gpu_matte_wait_not_completed",
                )?;
                let input_value = plan.materialization(*input).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_matte_input_materialization_missing",
                    },
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_matte_output_materialization_missing",
                    },
                )?;
                let scene_linear = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let alpha_mask = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::AlphaMask,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let output_format = if matches!(
                    step,
                    PreparedHeterogeneousGpuStep::Dispatch(
                        PreparedHeterogeneousGpuDispatch::MatteFeather { .. }
                    )
                ) {
                    alpha_mask
                } else {
                    scene_linear
                };
                require_plan(
                    input_value.completion() == waits[0]
                        && output_value.completion() == *signal
                        && output_value.value() == *node
                        && input_value.residency().format().exact_format() == Some(alpha_mask)
                        && output_value.residency().format().exact_format() == Some(output_format),
                    "gpu_matte_value_domain_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_matte_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_matte_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(PreparedHeterogeneousGpuDispatch::Copy {
                node,
                input,
                output,
                waits,
                signal,
            }) => {
                require_plan(live.contains(input), "gpu_copy_input_not_live")?;
                require_plan(waits.len() == 1, "gpu_copy_wait_arity")?;
                let input_value = plan.materialization(*input).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_copy_input_materialization_missing",
                    },
                )?;
                require_plan(
                    waits[0] == input_value.completion() && completed.contains(&waits[0]),
                    "gpu_copy_wait_not_completed",
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_copy_output_materialization_missing",
                    },
                )?;
                require_plan(
                    output_value.completion() == *signal && output_value.value() == *node,
                    "gpu_copy_output_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_copy_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_copy_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(PreparedHeterogeneousGpuDispatch::Blend {
                node,
                base,
                overlay,
                output,
                waits,
                signal,
                ..
            }) => {
                require_plan(
                    live.contains(base) && live.contains(overlay),
                    "gpu_blend_input_not_live",
                )?;
                require_plan(
                    waits.len() == 2 && waits.iter().all(|wait| completed.contains(wait)),
                    "gpu_blend_wait_not_completed",
                )?;
                let base_value = plan.materialization(*base).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_blend_base_materialization_missing",
                    },
                )?;
                let overlay_value = plan.materialization(*overlay).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_blend_overlay_materialization_missing",
                    },
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_blend_output_materialization_missing",
                    },
                )?;
                require_plan(
                    base_value.completion() == waits[0]
                        && overlay_value.completion() == waits[1]
                        && output_value.completion() == *signal
                        && output_value.value() == *node,
                    "gpu_blend_value_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_blend_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_blend_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(PreparedHeterogeneousGpuDispatch::Mask {
                node,
                input,
                mask,
                output,
                waits,
                signal,
                ..
            })
            | PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::FillMatte {
                    node,
                    input,
                    mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::SetMatte {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::DisplacementMap {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::GlassMap {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::VectorBlurMap {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::CameraLensBlurMap {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::DataPlane {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::SurfaceProjection {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                }
                | PreparedHeterogeneousGpuDispatch::LightingEffectsMap {
                    node,
                    input,
                    auxiliary: mask,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(
                    live.contains(input) && live.contains(mask),
                    "gpu_mask_input_not_live",
                )?;
                require_plan(
                    waits.len() == 2 && waits.iter().all(|wait| completed.contains(wait)),
                    "gpu_mask_wait_not_completed",
                )?;
                let input_value = plan.materialization(*input).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_mask_input_materialization_missing",
                    },
                )?;
                let mask_value = plan.materialization(*mask).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_mask_matte_materialization_missing",
                    },
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_mask_output_materialization_missing",
                    },
                )?;
                let scene_linear = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let auxiliary_domain = if matches!(
                    step,
                    PreparedHeterogeneousGpuStep::Dispatch(
                        PreparedHeterogeneousGpuDispatch::ChannelCombinerLayer { .. }
                            | PreparedHeterogeneousGpuDispatch::SetMatte { .. }
                            | PreparedHeterogeneousGpuDispatch::DisplacementMap { .. }
                            | PreparedHeterogeneousGpuDispatch::GlassMap { .. }
                            | PreparedHeterogeneousGpuDispatch::VectorBlurMap { .. }
                            | PreparedHeterogeneousGpuDispatch::CameraLensBlurMap { .. }
                            | PreparedHeterogeneousGpuDispatch::DataPlane { .. }
                            | PreparedHeterogeneousGpuDispatch::SurfaceProjection { .. }
                            | PreparedHeterogeneousGpuDispatch::LightingEffectsMap { .. }
                    )
                ) {
                    EffectColorDomain::SceneLinearRgb
                } else {
                    EffectColorDomain::AlphaMask
                };
                let auxiliary_format = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    auxiliary_domain,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let output_format = if matches!(
                    step,
                    PreparedHeterogeneousGpuStep::Dispatch(
                        PreparedHeterogeneousGpuDispatch::SetMatte {
                            pass: mondrian_effects::EffectGpuSpatialPass::SetMatte {
                                output_matte: true,
                                ..
                            },
                            ..
                        }
                    )
                ) {
                    EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        EffectColorDomain::AlphaMask,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    )
                } else {
                    scene_linear
                };
                require_plan(
                    input_value.completion() == waits[0]
                        && mask_value.completion() == waits[1]
                        && output_value.completion() == *signal
                        && output_value.value() == *node
                        && input_value.residency().format().exact_format() == Some(scene_linear)
                        && mask_value.residency().format().exact_format() == Some(auxiliary_format)
                        && output_value.residency().format().exact_format() == Some(output_format),
                    "gpu_mask_value_domain_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_mask_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_mask_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::MaskCombine {
                    node,
                    left,
                    right,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(
                    live.contains(left) && live.contains(right),
                    "gpu_mask_combine_input_not_live",
                )?;
                require_plan(
                    waits.len() == 2 && waits.iter().all(|wait| completed.contains(wait)),
                    "gpu_mask_combine_wait_not_completed",
                )?;
                let left_value = plan.materialization(*left).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_mask_combine_left_materialization_missing",
                    },
                )?;
                let right_value = plan.materialization(*right).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_mask_combine_right_materialization_missing",
                    },
                )?;
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_mask_combine_output_materialization_missing",
                    },
                )?;
                let alpha_mask = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::AlphaMask,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                require_plan(
                    left_value.completion() == waits[0]
                        && right_value.completion() == waits[1]
                        && output_value.completion() == *signal
                        && output_value.value() == *node
                        && left_value.residency().format().exact_format() == Some(alpha_mask)
                        && right_value.residency().format().exact_format() == Some(alpha_mask)
                        && output_value.residency().format().exact_format() == Some(alpha_mask),
                    "gpu_mask_combine_value_domain_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_mask_combine_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_mask_combine_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::MatteMix {
                    node,
                    base,
                    graded,
                    matte,
                    amount: _,
                    output,
                    waits,
                    signal,
                },
            ) => {
                require_plan(
                    live.contains(base) && live.contains(graded) && live.contains(matte),
                    "gpu_matte_mix_input_not_live",
                )?;
                require_plan(
                    waits.len() == 3 && waits.iter().all(|wait| completed.contains(wait)),
                    "gpu_matte_mix_wait_not_completed",
                )?;
                let scene_linear = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let alpha_mask = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::AlphaMask,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                for (index, (input, expected_format)) in [
                    (*base, scene_linear),
                    (*graded, scene_linear),
                    (*matte, alpha_mask),
                ]
                .into_iter()
                .enumerate()
                {
                    let value = plan.materialization(input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_matte_mix_input_materialization_missing",
                        },
                    )?;
                    require_plan(
                        value.completion() == waits[index]
                            && value.residency().format().exact_format() == Some(expected_format),
                        "gpu_matte_mix_input_domain_or_token_mismatch",
                    )?;
                }
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_matte_mix_output_materialization_missing",
                    },
                )?;
                require_plan(
                    output_value.completion() == *signal
                        && output_value.value() == *node
                        && output_value.residency().format().exact_format() == Some(scene_linear),
                    "gpu_matte_mix_output_domain_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_matte_mix_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_matte_mix_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::PreviewWindow {
                    node,
                    original,
                    processed,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(
                    live.contains(original) && live.contains(processed),
                    "gpu_preview_window_input_not_live",
                )?;
                require_plan(
                    waits.len() == if original == processed { 1 } else { 2 }
                        && waits.iter().all(|wait| completed.contains(wait)),
                    "gpu_preview_window_wait_not_completed",
                )?;
                let scene_linear = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                for input in [original, processed] {
                    let value = plan.materialization(*input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_preview_window_input_materialization_missing",
                        },
                    )?;
                    require_plan(
                        waits.contains(&value.completion())
                            && value.residency().format().exact_format() == Some(scene_linear),
                        "gpu_preview_window_input_domain_or_token_mismatch",
                    )?;
                }
                let value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_preview_window_output_materialization_missing",
                    },
                )?;
                require_plan(
                    value.value() == *node
                        && value.completion() == *signal
                        && value.residency().format().exact_format() == Some(scene_linear),
                    "gpu_preview_window_output_domain_or_token_mismatch",
                )?;
                require_plan(
                    live.insert(*output),
                    "gpu_preview_window_output_already_live",
                )?;
                require_plan(
                    completed.insert(*signal),
                    "gpu_preview_window_signal_reused",
                )?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::GrainSampleBoxes {
                    node,
                    input,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(live.contains(input), "gpu_grain_sample_input_not_live")?;
                let scene_linear = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                );
                let source = plan.materialization(*input).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_grain_sample_input_materialization_missing",
                    },
                )?;
                require_plan(
                    waits.as_ref() == [source.completion()]
                        && completed.contains(&source.completion())
                        && source.residency().format().exact_format() == Some(scene_linear),
                    "gpu_grain_sample_input_domain_or_token_mismatch",
                )?;
                let value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_grain_sample_output_materialization_missing",
                    },
                )?;
                require_plan(
                    value.value() == *node
                        && value.completion() == *signal
                        && value.residency().format().exact_format() == Some(scene_linear),
                    "gpu_grain_sample_output_domain_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_grain_sample_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_grain_sample_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::MultiInput {
                    node,
                    inputs,
                    output,
                    waits,
                    signal,
                    ..
                },
            ) => {
                require_plan(inputs.len() >= 2, "gpu_multi_input_arity")?;
                require_plan(
                    inputs.iter().all(|input| live.contains(input)),
                    "gpu_multi_input_not_live",
                )?;
                require_plan(
                    waits.len() == inputs.len()
                        && waits.iter().all(|wait| completed.contains(wait)),
                    "gpu_multi_input_wait_not_completed",
                )?;
                for (input, wait) in inputs.iter().zip(waits.iter()) {
                    let input_value = plan.materialization(*input).ok_or(
                        HeterogeneousGpuContinuationError::InvalidPlan {
                            reason: "gpu_multi_input_materialization_missing",
                        },
                    )?;
                    require_plan(
                        input_value.completion() == *wait,
                        "gpu_multi_input_value_or_token_mismatch",
                    )?;
                }
                let output_value = plan.materialization(*output).ok_or(
                    HeterogeneousGpuContinuationError::InvalidPlan {
                        reason: "gpu_multi_input_output_materialization_missing",
                    },
                )?;
                require_plan(
                    output_value.completion() == *signal && output_value.value() == *node,
                    "gpu_multi_input_output_or_token_mismatch",
                )?;
                require_plan(live.insert(*output), "gpu_multi_input_output_already_live")?;
                require_plan(completed.insert(*signal), "gpu_multi_input_signal_reused")?;
                nodes.push(*node);
            }
            PreparedHeterogeneousGpuStep::Release { materialization, after } => {
                require_plan(
                    *materialization != suffix.output_materialization(),
                    "gpu_output_released",
                )?;
                require_plan(completed.contains(after), "gpu_release_before_completion")?;
                require_plan(live.remove(materialization), "gpu_release_not_live")?;
            }
        }
    }
    require_plan(nodes == suffix.node_ids(), "gpu_schedule_node_order")?;
    require_plan(
        live == HashSet::from([suffix.output_materialization()]),
        "gpu_schedule_live_set_not_closed",
    )?;
    let output = plan.materialization(suffix.output_materialization()).ok_or(
        HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "gpu_schedule_output_materialization_missing",
        },
    )?;
    require_plan(
        output.completion() == evidence.pending_output_token()
            && completed.contains(&evidence.pending_output_token()),
        "gpu_schedule_output_token",
    )
}

fn allocate_heterogeneous_gpu_batch_id(
) -> Result<HeterogeneousGpuBatchId, HeterogeneousGpuContinuationError> {
    NEXT_HETEROGENEOUS_GPU_BATCH_ID
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_add(1)
        })
        .map(HeterogeneousGpuBatchId)
        .map_err(|_| HeterogeneousGpuContinuationError::BatchIdentityExhausted)
}

fn require_binding(
    condition: bool,
    field: &'static str,
) -> Result<(), HeterogeneousGpuContinuationError> {
    if condition {
        Ok(())
    } else {
        Err(HeterogeneousGpuContinuationError::BindingMismatch { field })
    }
}

fn require_plan(
    condition: bool,
    reason: &'static str,
) -> Result<(), HeterogeneousGpuContinuationError> {
    if condition {
        Ok(())
    } else {
        Err(HeterogeneousGpuContinuationError::InvalidPlan { reason })
    }
}

fn enforce_resource_grant(
    kind: HeterogeneousGpuResourceKind,
    required: u64,
    limit: u64,
) -> Result<(), HeterogeneousGpuContinuationError> {
    if required <= limit {
        Ok(())
    } else {
        Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded { kind, required, limit })
    }
}

fn gpu_readback_frame_error(
    error: mondrian_effects::EffectFloatFrameError,
) -> HeterogeneousGpuContinuationError {
    match error {
        mondrian_effects::EffectFloatFrameError::AllocationUnavailable { required_bytes } => {
            HeterogeneousGpuContinuationError::ReadbackAllocationUnavailable { required_bytes }
        }
        error => HeterogeneousGpuContinuationError::FrameContract(error),
    }
}

// This readback route performs same-grid Effects. All CPU upload frontiers
// must name the source grid declared by the caller, before any GPU submission.
fn validate_gpu_readback_sampling(
    completion: &PreparedHeterogeneousCpuCompletion,
    sampling: mondrian_core::ImageSampling,
) -> Result<(), HeterogeneousGpuContinuationError> {
    if completion.boundary_values().iter().any(|value| value.sampling() != sampling) {
        return Err(HeterogeneousGpuContinuationError::InvalidPlan {
            reason: "readback_source_sampling_mismatch",
        });
    }
    Ok(())
}

fn admit_gpu_readback_frame(
    components: Vec<f32>,
    extent: EffectFrameExtent,
    alpha: mondrian_core::ColorFrameAlpha,
    sampling: mondrian_core::ImageSampling,
) -> Result<mondrian_effects::EffectFloatFrame, HeterogeneousGpuContinuationError> {
    let chunks = components.chunks_exact(4);
    if !chunks.remainder().is_empty() {
        return Err(
            HeterogeneousGpuContinuationError::InvalidReadbackComponents {
                components: components.len(),
            },
        );
    }
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        alpha,
    );
    // This is the existing scalar-to-pixel allocation. Complete-frame admission
    // and finite/alpha checks run in that same collection pass, without cloning.
    mondrian_effects::EffectFloatFrame::from_samples(
        extent,
        format,
        sampling,
        chunks.map(|rgba| [rgba[0], rgba[1], rgba[2], rgba[3]]),
    )
    .map_err(gpu_readback_frame_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::automation::{
        PropertyHost, PropertyMutation, PropertyValue, QualifierSample, QualifierSampleOperation,
        QualifierSampleSet,
    };
    use mondrian_core::{
        effect_data::{EffectNode, EffectType},
        BlendMode, TimelineTime,
    };
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, compile_reference_render_graph, CompiledEffectGraph,
        EffectExecutionSession, EffectExecutionSessionConfig, EffectGraphBuilderState,
        EffectNodeExt, EffectRenderOp, MaskComponent, MaskEvaluation, MaskOp, MaskShape,
        PreparedEffectProgram, PreparedHeterogeneousEffectWork,
    };

    const GENERATION: u64 = 17;
    const FRAME_SEED: i64 = 29;
    const EXTENT: EffectFrameExtent = EffectFrameExtent::new(4, 3);
    const WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec2020;

    fn generous_graph_budget() -> EffectGraphExecutionBudget {
        EffectGraphExecutionBudget::new(
            16 * 1024 * 1024,
            16 * 1024 * 1024,
            16 * 1024 * 1024,
            32,
            64,
        )
    }

    fn generous_gpu_grant() -> HeterogeneousGpuResourceGrant {
        HeterogeneousGpuResourceGrant::new(16 * 1024 * 1024, 16 * 1024 * 1024, 64, 16 * 1024 * 1024)
    }

    fn gpu_test_deadline() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    fn tracer_graph() -> Arc<CompiledEffectGraph> {
        let blur = EffectNode::with_defaults(EffectType::GaussianBlur);
        let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
        correction
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::BasicCorrection.property_path("master_exposure"),
                value: PropertyValue::Float(0.25),
            })
            .expect("set Basic Correction exposure");
        let mut grain = EffectNode::with_defaults(EffectType::Grain);
        // This heterogeneous tracer deliberately exercises the frozen legacy
        // amount-only Grain dialect (GPU point tail); fresh Grain is v2 CPU-only.
        grain.properties = mondrian_effects::legacy_grain_properties();
        grain
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::Grain.property_path("amount"),
                value: PropertyValue::Float(0.1),
            })
            .expect("set Grain amount");
        let effects = [blur, correction, grain];
        PreparedEffectProgram::prepare(&effects, &[], WORKING_SPACE)
            .expect("prepare heterogeneous test program")
            .evaluate(TimelineTime::ZERO)
            .expect("compile heterogeneous test graph")
    }

    fn gpu_dag_graph() -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let left = builder.add_unary_from(
            blurred,
            EffectRenderOp::ColorAdjust {
                exposure: 0.25,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WORKING_SPACE,
            },
        );
        let right = builder.add_unary_from(blurred, EffectRenderOp::Grain { amount: 0.1 });
        let output = builder.add_blend(left, right, BlendMode::Screen, 0.4);
        builder.set_current_output(output);
        compile_reference_render_graph(builder.finish()).expect("compile GPU DAG graph")
    }

    fn gpu_multi_input_graph() -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let left = builder.add_unary_from(
            blurred,
            EffectRenderOp::ColorAdjust {
                exposure: 0.2,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WORKING_SPACE,
            },
        );
        let middle = builder.add_unary_from(blurred, EffectRenderOp::Grain { amount: 0.1 });
        let right = builder.add_unary_from(
            blurred,
            EffectRenderOp::ColorAdjust {
                exposure: -0.15,
                contrast: 1.1,
                saturation: 0.9,
                working_color_space: WORKING_SPACE,
            },
        );
        let output = builder.add_multi_input(vec![left, middle, right], BlendMode::SoftLight, 0.35);
        builder.set_current_output(output);
        compile_reference_render_graph(builder.finish()).expect("compile GPU MultiInput graph")
    }

    fn gpu_identity_copy_graph() -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let output = builder.add_multi_input(vec![blurred], BlendMode::Normal, 0.0);
        builder.set_current_output(output);
        compile_reference_render_graph(builder.finish()).expect("compile GPU identity-copy graph")
    }

    fn gpu_two_value_frontier_graph() -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let blurred = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let sharpened = builder.add_unary_from(source, EffectRenderOp::Sharpen { amount: 0.4 });
        let output = builder.add_blend(blurred, sharpened, BlendMode::Screen, 0.6);
        builder.set_current_output(output);
        compile_reference_render_graph(builder.finish()).expect("compile two-value frontier graph")
    }

    fn gpu_mask_graph(invert: bool, mask_op: MaskOp) -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let filtered = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let mask = builder.add_mask_source(
            MaskShape::Rectangle {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                corner_radius: 0.0,
            },
            0.0,
            0.0,
            0.35,
        );
        let output = builder.add_mask(filtered, mask, invert, mask_op);
        builder.set_current_output(output);
        compile_reference_render_graph(builder.finish()).expect("compile GPU Mask graph")
    }

    fn gpu_power_window_graph() -> Arc<CompiledEffectGraph> {
        let mut correction = EffectNode::with_defaults(EffectType::BasicCorrection);
        correction
            .set_static_value_by_parameter(
                &EffectType::BasicCorrection
                    .parameter_id("master_exposure")
                    .expect("exposure parameter ID"),
                PropertyValue::Float(0.75),
            )
            .expect("set Power Window grade");
        let rectangle = MaskComponent::new(
            "Rectangle Window".to_owned(),
            MaskEvaluation {
                shape: MaskShape::Rectangle {
                    x: 0.08,
                    y: 0.1,
                    width: 0.78,
                    height: 0.72,
                    corner_radius: 0.12,
                },
                feather: 0.8,
                opacity: 0.85,
                ..MaskEvaluation::default()
            },
        );
        let ellipse = MaskComponent::new(
            "Ellipse Window".to_owned(),
            MaskEvaluation {
                shape: MaskShape::Ellipse {
                    center: glam::Vec2::new(0.62, 0.48),
                    radii: glam::Vec2::new(0.28, 0.35),
                },
                feather: 0.5,
                opacity: 0.65,
                invert: true,
                mask_op: MaskOp::Difference,
                ..MaskEvaluation::default()
            },
        );
        PreparedEffectProgram::prepare(&[correction], &[rectangle, ellipse], WORKING_SPACE)
            .expect("prepare Power Window program")
            .evaluate(TimelineTime::ZERO)
            .expect("compile Power Window graph")
    }

    fn qualifier_graph(
        mode: &str,
        matte_preview: bool,
        invert: bool,
        denoise_radius: i64,
        blur_radius: f32,
    ) -> Arc<CompiledEffectGraph> {
        let mut qualifier = EffectNode::with_defaults(EffectType::Qualifier);
        // KEY-14: this tracer deliberately exercises the frozen legacy 19-key
        // Qualifier dialect (tag 14/15, old CPU/GPU lane). Fresh nodes carry the
        // 41-key HSL Keyer bag with its own dispatch (`QualifierKeyer`, tag 202).
        qualifier.properties = mondrian_effects::legacy_qualifier_properties();
        let samples = QualifierSampleSet::new(vec![
            QualifierSample::new([0.0, 1.0, 0.0], QualifierSampleOperation::Include),
            QualifierSample::new([1.0, 0.0, 0.0], QualifierSampleOperation::Exclude),
            QualifierSample::new([0.1, 0.8, 0.2], QualifierSampleOperation::Include),
        ])
        .expect("valid qualifier samples");
        for (parameter, value) in [
            ("mode", PropertyValue::Enum(mode.to_owned())),
            ("samples", PropertyValue::QualifierSamples(samples)),
            ("three_d_tolerance", PropertyValue::Float(0.2)),
            ("three_d_softness", PropertyValue::Float(0.15)),
            ("denoise_radius", PropertyValue::Int(denoise_radius)),
            ("blur_radius", PropertyValue::Float(blur_radius)),
            ("clean_black", PropertyValue::Float(0.08)),
            ("clean_white", PropertyValue::Float(0.12)),
            ("invert", PropertyValue::Bool(invert)),
            ("matte_preview", PropertyValue::Bool(matte_preview)),
        ] {
            qualifier
                .set_static_value_by_parameter(
                    &EffectType::Qualifier.parameter_id(parameter).expect("qualifier parameter ID"),
                    value,
                )
                .expect("set qualifier parameter");
        }
        let cpu_frontier = EffectNode::with_defaults(EffectType::GaussianBlur);
        PreparedEffectProgram::prepare(&[cpu_frontier, qualifier], &[], WORKING_SPACE)
            .expect("prepare qualifier program")
            .evaluate(TimelineTime::ZERO)
            .expect("compile qualifier graph")
    }

    #[test]
    fn fresh_hsl_keyer_routes_both_dialects_to_the_typed_device_suffix() {
        // Both the frozen Stage-A bag and today's Stage-B controls are HSL
        // Keyer inputs. Neither may dispatch the legacy GPU qualifier.
        let fresh = EffectNode::with_defaults(EffectType::Qualifier);
        let filters = ["pre_filter", "post_filter"]
            .map(|name| EffectType::Qualifier.parameter_id(name).unwrap());
        let mut stage_a = fresh.clone();
        stage_a.properties = Default::default();
        for (_, property) in fresh.properties.iter() {
            if !filters.contains(property.descriptor.parameter_id()) {
                stage_a.properties.upsert(property.clone());
            }
        }
        assert_eq!(fresh.properties.iter().count(), 41);
        assert_eq!(stage_a.properties.iter().count(), 39);
        for fresh in [fresh, stage_a] {
            let compiled = mondrian_effects::compile_clip_effect_graph(
                &[EffectNode::with_defaults(EffectType::GaussianBlur), fresh],
                &[],
                TimelineTime::ZERO,
                WORKING_SPACE,
            )
            .expect("compile fresh HSL Keyer");
            assert!(
                mondrian_effects::compiled_effect_graph_supports_rgba_f32(&compiled),
                "fresh HSL Keyer must execute on the CPU Float32 path"
            );
            let capability = HeterogeneousGpuExecutionCapability::scene_linear_f32()
                .expect("renderer capability");
            let prepared = PreparedHeterogeneousEffectWork::prepare(
                compiled,
                capability.environment(),
                capability.request(EXTENT, generous_graph_budget()),
            )
            .expect("fresh HSL Keyer plans after a single CPU blur");
            assert_eq!(prepared.cpu_nodes().len(), 1);
            let suffix = prepared.gpu_suffix();
            assert_eq!(suffix.node_ids().len(), 2);
            assert!(suffix.steps().iter().any(|step| matches!(
                step,
                PreparedHeterogeneousGpuStep::Dispatch(
                    PreparedHeterogeneousGpuDispatch::KeyMatte {
                        producer: mondrian_effects::GpuMatteSelection::QualifierKeyer(_),
                        ..
                    }
                )
            )));
            assert_eq!(
                prepared.plan().output_materialization(),
                suffix.output_materialization()
            );
            let demand = gpu_recording_device_demand(prepared.plan(), suffix).unwrap();
            let image = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
            assert_eq!(demand.materializations, 3);
            assert_eq!(demand.bytes, 3 * image + 512);
        }
    }

    fn test_input() -> Vec<[f32; 4]> {
        (0..EXTENT.width() * EXTENT.height())
            .map(|index| {
                let value = index as f32 / 11.0;
                [
                    -0.1 + value * 1.2,
                    1.1 - value * 0.8,
                    0.2 + value * 0.9,
                    if index == 0 { 0.0 } else { 1.0 },
                ]
            })
            .collect()
    }

    fn cpu_completion(
        graph: Arc<CompiledEffectGraph>,
        input: &[[f32; 4]],
    ) -> PreparedHeterogeneousCpuCompletion {
        cpu_completion_with_gpu_node_count(graph, input, 2)
    }

    fn cpu_completion_with_gpu_node_count(
        graph: Arc<CompiledEffectGraph>,
        input: &[[f32; 4]],
        expected_gpu_nodes: usize,
    ) -> PreparedHeterogeneousCpuCompletion {
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            graph,
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare heterogeneous GPU work");
        assert_eq!(prepared.cpu_nodes().len(), 1);
        assert_eq!(prepared.gpu_suffix().node_ids().len(), expected_gpu_nodes);
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute CPU prefix")
    }

    fn request(
        graph: &CompiledEffectGraph,
        grant: HeterogeneousGpuResourceGrant,
    ) -> HeterogeneousGpuContinuationRequest {
        HeterogeneousGpuContinuationRequest::new(
            HeterogeneousGpuContinuationBinding::new(
                graph.semantic_fingerprint(),
                GENERATION,
                EXTENT,
                FRAME_SEED,
                WORKING_SPACE,
            ),
            grant,
        )
    }

    fn cpu_only_graph() -> Arc<CompiledEffectGraph> {
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::GaussianBlur { radius: 1.0 });
        compile_reference_render_graph(builder.finish()).expect("CPU-only graph")
    }

    #[test]
    fn cpu_frontier_refuses_readback_sampling_relabel_before_gpu_execution() {
        let graph = cpu_only_graph();
        let completion = cpu_completion_with_gpu_node_count(graph, &test_input(), 0);
        assert!(!completion.boundary_values().is_empty());
        validate_gpu_readback_sampling(&completion, mondrian_core::ImageSampling::UNIT_SQUARE)
            .unwrap();
        let other = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(3, 4),
            ],
        )
        .unwrap();
        assert!(matches!(
            validate_gpu_readback_sampling(&completion, other),
            Err(HeterogeneousGpuContinuationError::InvalidPlan {
                reason: "readback_source_sampling_mismatch"
            })
        ));
        assert!(completion
            .boundary_values()
            .iter()
            .all(|value| value.sampling() == mondrian_core::ImageSampling::UNIT_SQUARE));
    }

    #[test]
    fn cpu_only_upload_keeps_exact_tokens_and_resource_admission() {
        let graph = cpu_only_graph();
        let input = test_input();
        let completion = cpu_completion_with_gpu_node_count(Arc::clone(&graph), &input, 0);
        assert!(completion.gpu_suffix().steps().is_empty());
        validate_completion(request(&graph, generous_gpu_grant()), &completion)
            .expect("the actual output upload is a complete GPU continuation");
        let demand =
            gpu_recording_device_demand(completion.execution_plan(), completion.gpu_suffix())
                .expect("one uploaded output texture");
        let bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
        assert_eq!(demand.bytes, bytes);
        assert_eq!(demand.materializations, 1);
        for (grant, expected_kind) in [
            (
                HeterogeneousGpuResourceGrant::new(bytes - 1, bytes, 1, 0),
                HeterogeneousGpuResourceKind::UploadBytes,
            ),
            (
                HeterogeneousGpuResourceGrant::new(bytes, bytes - 1, 1, 0),
                HeterogeneousGpuResourceKind::DeviceBytes,
            ),
            (
                HeterogeneousGpuResourceGrant::new(bytes, bytes, 0, 0),
                HeterogeneousGpuResourceKind::DeviceMaterializations,
            ),
        ] {
            assert!(
                matches!(validate_completion(request(&graph, grant), &completion),
                Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded { kind, .. }) if kind == expected_kind)
            );
        }
        let stale = HeterogeneousGpuContinuationRequest::new(
            HeterogeneousGpuContinuationBinding::new(
                graph.semantic_fingerprint(),
                GENERATION + 1,
                EXTENT,
                FRAME_SEED,
                WORKING_SPACE,
            ),
            generous_gpu_grant(),
        );
        assert!(matches!(
            validate_completion(stale, &completion),
            Err(HeterogeneousGpuContinuationError::BindingMismatch { field: "generation" })
        ));
    }

    #[tokio::test]
    #[ignore = "explicit qualification requires a real GPU adapter and Float32 readback"]
    async fn real_wgpu_cpu_only_output_upload_preserves_pixels_without_extra_effect() {
        let context = GpuContext::new().await.expect("real GPU adapter required");
        eprintln!("CPU-only upload adapter: {:?}", context.adapter.get_info());
        let graph = cpu_only_graph();
        let input = test_input();
        let completion = cpu_completion_with_gpu_node_count(Arc::clone(&graph), &input, 0);
        let expected = completion.boundary_values()[0].cpu_frame().unwrap().pixels().to_vec();
        let output_token = completion.evidence().pending_output_token();
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("GPU runtime");
        let output = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("actual upload and readback");
        assert_eq!(output.frame().rgba_f32().data, expected);
        assert_eq!(output.evidence().completed_output_token(), output_token);
        assert!(output.evidence().readback_bytes().is_some());
        assert!(
            runtime.table.is_empty(),
            "upload/readback returns every owned texture"
        );
        assert!(!runtime.is_poisoned());
    }

    #[test]
    fn capability_owns_exact_cpu_to_gpu_scene_linear_route() {
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let graph_request = capability.request(EXTENT, generous_graph_budget());
        assert_eq!(graph_request.frame_extent(), EXTENT);
        assert_eq!(
            graph_request.input_residency().format().exact_format(),
            Some(EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage
            ))
        );
        assert_eq!(
            graph_request.output_residency().format(),
            graph_request.input_residency().format()
        );
        assert_ne!(
            graph_request.input_residency().lane(),
            graph_request.output_residency().lane()
        );
    }

    #[test]
    fn heterogeneous_wait_control_is_cancellable_and_uses_one_deadline() {
        let now = Instant::now();
        assert!(matches!(
            heterogeneous_gpu_poll_timeout(true, now, now + Duration::from_secs(1)),
            Err(HeterogeneousGpuContinuationError::Canceled)
        ));
        assert!(matches!(
            heterogeneous_gpu_poll_timeout(false, now, now),
            Err(HeterogeneousGpuContinuationError::DeadlineExceeded)
        ));
        assert_eq!(
            heterogeneous_gpu_poll_timeout(
                false,
                now,
                now + HETEROGENEOUS_GPU_WAIT_SLICE + Duration::from_secs(1),
            )
            .expect("future deadline"),
            HETEROGENEOUS_GPU_WAIT_SLICE
        );
    }

    #[test]
    fn validation_rejects_stale_binding_and_undersized_grant_before_recording() {
        let graph = tracer_graph();
        let input = test_input();
        let completion = cpu_completion(Arc::clone(&graph), &input);
        let stale = HeterogeneousGpuContinuationRequest::new(
            HeterogeneousGpuContinuationBinding::new(
                graph.semantic_fingerprint(),
                GENERATION + 1,
                EXTENT,
                FRAME_SEED,
                WORKING_SPACE,
            ),
            generous_gpu_grant(),
        );
        assert!(matches!(
            validate_completion(stale, &completion),
            Err(HeterogeneousGpuContinuationError::BindingMismatch { field: "generation" })
        ));
        let wrong_working_space = HeterogeneousGpuContinuationRequest::new(
            HeterogeneousGpuContinuationBinding::new(
                graph.semantic_fingerprint(),
                GENERATION,
                EXTENT,
                FRAME_SEED,
                WorkingColorSpace::LinearRec709,
            ),
            generous_gpu_grant(),
        );
        assert!(matches!(
            validate_completion(wrong_working_space, &completion),
            Err(HeterogeneousGpuContinuationError::BindingMismatch {
                field: "working_color_space"
            })
        ));
        let tiny = request(
            &graph,
            HeterogeneousGpuResourceGrant::new(1, u64::MAX, u64::MAX, 0),
        );
        assert!(matches!(
            validate_completion(tiny, &completion),
            Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::UploadBytes,
                ..
            })
        ));
    }

    #[test]
    fn gpu_dag_requires_the_adapters_non_aliasing_recording_residency() {
        let graph = gpu_dag_graph();
        let input = test_input();
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&graph),
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare GPU DAG continuation");
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        let completion = prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute DAG CPU prefix");
        let abstract_peak_bytes = completion.execution_plan().peak_device_bytes();
        let abstract_peak_materializations =
            completion.execution_plan().peak_device_materializations();
        let recording =
            gpu_recording_device_demand(completion.execution_plan(), completion.gpu_suffix())
                .expect("recording residency");
        assert!(recording.bytes > abstract_peak_bytes);
        assert!(recording.materializations > abstract_peak_materializations);
        let abstract_only = HeterogeneousGpuResourceGrant::new(
            16 * 1024 * 1024,
            abstract_peak_bytes,
            u64::MAX,
            16 * 1024 * 1024,
        );
        assert!(matches!(
            validate_completion(request(&graph, abstract_only), &completion),
            Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::DeviceBytes,
                required,
                limit,
            }) if required == recording.bytes && limit == abstract_peak_bytes
        ));
        let abstract_count_only = HeterogeneousGpuResourceGrant::new(
            16 * 1024 * 1024,
            u64::MAX,
            abstract_peak_materializations,
            16 * 1024 * 1024,
        );
        assert!(matches!(
            validate_completion(request(&graph, abstract_count_only), &completion),
            Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::DeviceMaterializations,
                required,
                limit,
            }) if required == recording.materializations
                && limit == abstract_peak_materializations
        ));
    }

    #[tokio::test]
    #[ignore = "explicit qualification requires a real GPU adapter and Float32 readback"]
    async fn real_wgpu_float_readback_refuses_nonfinite_image_without_poisoning_device() {
        let context = GpuContext::new()
            .await
            .expect("explicit GPU qualification must have a real adapter");
        eprintln!(
            "explicit Float32 readback adapter: {:?}",
            context.adapter.get_info()
        );
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let prefix = builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let output = builder.add_unary_from(
            prefix,
            EffectRenderOp::ColorAdjust {
                exposure: 4.0,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: WORKING_SPACE,
            },
        );
        builder.set_current_output(output);
        let graph = compile_reference_render_graph(builder.finish())
            .expect("compile CPU blur followed by GPU exposure");
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("GPU continuation runtime");
        let cancellation = ExecutionCancellationToken::new();
        let pixels = EXTENT.width() as usize * EXTENT.height() as usize;
        let positive = vec![[0.25, 0.25, 0.25, 1.0]; pixels];
        let completion = cpu_completion_with_gpu_node_count(Arc::clone(&graph), &positive, 1);
        assert_eq!(
            completion.evidence().transfers().len(),
            1,
            "exercise a concrete CPU-to-GPU frontier"
        );
        assert_eq!(
            completion.gpu_suffix().node_ids().len(),
            1,
            "the exposure runs on the actual GPU suffix"
        );
        let accepted = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &cancellation,
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect(
                "finite positive control must execute and read back before the overflow oracle",
            );
        assert!(accepted
            .frame()
            .rgba_f32()
            .data
            .iter()
            .all(|pixel| pixel.iter().all(|value| value.is_finite())));
        assert!(
            accepted.frame().rgba_f32().data.iter().all(|pixel| pixel[0] > 1.0),
            "positive control proves the GPU exposure executed"
        );
        assert!(accepted.evidence().readback_bytes().is_some());

        // Blur remains below MAX; the legal +4-stop GPU exposure overflows.
        let large = vec![[f32::MAX / 4.0, f32::MAX / 4.0, f32::MAX / 4.0, 1.0]; pixels];
        assert!(large.iter().all(|pixel| pixel.iter().all(|value| value.is_finite())));
        let completion = cpu_completion_with_gpu_node_count(Arc::clone(&graph), &large, 1);
        assert_eq!(completion.gpu_suffix().node_ids().len(), 1);
        let rejected = runtime.execute_to_cpu(
            request(&graph, generous_gpu_grant()),
            completion,
            &cancellation,
            gpu_test_deadline(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        );
        assert!(
            !runtime.is_poisoned(),
            "invalid image samples after observed completion are not a device failure"
        );
        assert!(
            runtime.table.is_empty(),
            "failed image publication releases owned output/uploads"
        );
        let recovered = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                cpu_completion_with_gpu_node_count(Arc::clone(&graph), &positive, 1),
                &cancellation,
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("the same healthy GPU runtime must accept the next finite frame");
        assert!(recovered
            .frame()
            .rgba_f32()
            .data
            .iter()
            .all(|pixel| pixel.iter().all(|value| value.is_finite())));
        assert!(runtime.table.is_empty());
        assert!(
            rejected.is_err(),
            "GPU arithmetic overflow must refuse complete CPU-frame publication"
        );
        assert!(
            matches!(
                rejected,
                Err(HeterogeneousGpuContinuationError::FrameContract(
                    mondrian_effects::EffectFloatFrameError::InvalidSample { .. }
                ))
            ),
            "the completed overflow is an image contract refusal, not a transport/device error"
        );
    }

    #[tokio::test]
    async fn real_wgpu_continuation_matches_complete_cpu_graph_and_proves_readback() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU continuation test: no GPU adapter available");
            return;
        };
        let graph = tracer_graph();
        let input = test_input();
        let expected = apply_compiled_effect_graph_rgba_f32(
            mondrian_effects::EffectFloatFrameView::new(
                mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            FRAME_SEED,
        )
        .expect("complete CPU graph reference");
        let token_reference = cpu_completion(Arc::clone(&graph), &input);
        let expected_uploads = token_reference.evidence().transfers().to_vec();
        let expected_output_token = token_reference.evidence().pending_output_token();
        let pool = Arc::new(GpuColorFrameWgpuResourcePool::new(
            GpuColorFrameWgpuResourcePoolOptions::default(),
        ));
        let mut runtime =
            HeterogeneousGpuContinuationRuntime::with_resource_pool(context, Arc::clone(&pool))
                .expect("heterogeneous GPU runtime");
        let cancellation = ExecutionCancellationToken::new();

        for attempt in 0..2 {
            let completion = cpu_completion(Arc::clone(&graph), &input);
            let completed = runtime
                .execute_to_cpu(
                    request(&graph, generous_gpu_grant()),
                    completion,
                    &cancellation,
                    gpu_test_deadline(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                )
                .expect("execute and read back heterogeneous GPU continuation");

            assert_eq!(completed.evidence().completed_uploads(), expected_uploads);
            assert_eq!(
                completed.evidence().completed_output_token(),
                expected_output_token
            );
            assert!(completed.evidence().readback_bytes().is_some());
            assert_eq!(completed.frame().rgba_f32().data.len(), expected.len());
            for (actual, expected) in completed.frame().rgba_f32().data.iter().zip(expected.iter())
            {
                for channel in 0..4 {
                    assert!(
                        (actual[channel] - expected[channel]).abs() <= 2.0e-5,
                        "attempt {attempt} channel {channel}: actual={} expected={}",
                        actual[channel],
                        expected[channel]
                    );
                }
            }
        }
        let diagnostics = pool.diagnostics();
        assert!(
            diagnostics.hits >= 2,
            "the second frame must reuse both exact-contract textures: {diagnostics:?}"
        );
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
    }

    #[tokio::test]
    async fn real_wgpu_gpu_dag_fanout_join_matches_scalar_reference() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU DAG test: no GPU adapter available");
            return;
        };
        let graph = gpu_dag_graph();
        let input = test_input();
        let expected = apply_compiled_effect_graph_rgba_f32(
            mondrian_effects::EffectFloatFrameView::new(
                mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            FRAME_SEED,
        )
        .expect("complete CPU DAG reference");
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&graph),
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare GPU DAG continuation");
        assert_eq!(prepared.cpu_nodes().len(), 1);
        assert_eq!(prepared.gpu_suffix().node_ids().len(), 3);
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        let completion = prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute DAG CPU prefix");
        let pool = Arc::new(GpuColorFrameWgpuResourcePool::new(
            GpuColorFrameWgpuResourcePoolOptions::default(),
        ));
        let mut runtime =
            HeterogeneousGpuContinuationRuntime::with_resource_pool(context, Arc::clone(&pool))
                .expect("heterogeneous GPU runtime");
        let completed = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("execute GPU DAG and read back");
        assert!(
            completed.evidence().recorded().recorded_device_bytes()
                > completed.evidence().recorded().peak_device_bytes(),
            "the one-submission Adapter grant must expose its conservative non-aliasing residency"
        );
        assert!(
            completed.evidence().recorded().recorded_device_materializations()
                > completed.evidence().recorded().peak_device_materializations(),
            "the one-submission Adapter grant must expose its physical texture count"
        );
        for (actual, expected) in completed.frame().rgba_f32().data.iter().zip(expected.iter()) {
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 8.0e-5,
                    "channel {channel}: actual={} expected={}",
                    actual[channel],
                    expected[channel]
                );
            }
        }
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
    }

    #[tokio::test]
    async fn real_wgpu_multi_input_join_matches_ordered_scalar_and_accounts_private_scratch() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU MultiInput test: no GPU adapter available");
            return;
        };
        let graph = gpu_multi_input_graph();
        let input = test_input();
        let expected = apply_compiled_effect_graph_rgba_f32(
            mondrian_effects::EffectFloatFrameView::new(
                mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            FRAME_SEED,
        )
        .expect("complete CPU MultiInput reference");
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&graph),
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare GPU MultiInput continuation");
        assert_eq!(prepared.cpu_nodes().len(), 1);
        assert_eq!(prepared.gpu_suffix().node_ids().len(), 4);

        let frame_bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
        let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
            prepared.plan(),
            prepared.gpu_suffix(),
        )
        .expect("MultiInput recording requirements");
        assert_eq!(requirements.device_materializations(), 6);
        assert_eq!(requirements.device_bytes(), frame_bytes * 6);
        let scratch_omitting_grant = HeterogeneousGpuResourceGrant::new(
            frame_bytes,
            requirements.device_bytes(),
            requirements.device_materializations() - 1,
            frame_bytes,
        );
        assert!(matches!(
            requirements.validate(scratch_omitting_grant),
            Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::DeviceMaterializations,
                required: 6,
                limit: 5,
            })
        ));

        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        let completion = prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute MultiInput CPU prefix");
        let pool = Arc::new(GpuColorFrameWgpuResourcePool::new(
            GpuColorFrameWgpuResourcePoolOptions::default(),
        ));
        let mut runtime =
            HeterogeneousGpuContinuationRuntime::with_resource_pool(context, Arc::clone(&pool))
                .expect("heterogeneous GPU runtime");
        let completed = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("execute GPU MultiInput and read back");
        assert_eq!(
            completed.evidence().recorded().recorded_device_materializations(),
            requirements.device_materializations()
        );
        assert_eq!(
            completed.evidence().recorded().recorded_device_bytes(),
            requirements.device_bytes()
        );
        for (actual, expected) in completed.frame().rgba_f32().data.iter().zip(expected.iter()) {
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 1.0e-4,
                    "channel {channel}: actual={} expected={}",
                    actual[channel],
                    expected[channel]
                );
            }
        }
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
    }

    #[tokio::test]
    async fn real_wgpu_identity_copy_is_bit_exact_and_has_distinct_resource_authority() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU identity-copy test: no GPU adapter available");
            return;
        };
        let graph = gpu_identity_copy_graph();
        let input = test_input();
        let expected = apply_compiled_effect_graph_rgba_f32(
            mondrian_effects::EffectFloatFrameView::new(
                mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            FRAME_SEED,
        )
        .expect("complete CPU identity-copy reference");
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&graph),
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare GPU identity-copy continuation");
        assert!(matches!(
            prepared.gpu_suffix().steps().first(),
            Some(PreparedHeterogeneousGpuStep::Dispatch(
                PreparedHeterogeneousGpuDispatch::Copy { .. }
            ))
        ));

        let frame_bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
        let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
            prepared.plan(),
            prepared.gpu_suffix(),
        )
        .expect("identity-copy recording requirements");
        assert_eq!(requirements.device_materializations(), 2);
        assert_eq!(requirements.device_bytes(), frame_bytes * 2);

        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        let completion = prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute identity-copy CPU prefix");
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");
        let completed = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("execute GPU identity copy and read back");
        assert_eq!(
            completed.evidence().recorded().recorded_device_materializations(),
            requirements.device_materializations()
        );
        for (actual, expected) in completed.frame().rgba_f32().data.iter().zip(expected.iter()) {
            assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
        }
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
    }

    #[tokio::test]
    async fn real_wgpu_two_cpu_frontier_uploads_join_once_with_exact_evidence() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU multi-frontier test: no GPU adapter available");
            return;
        };
        let graph = gpu_two_value_frontier_graph();
        let input = test_input();
        let expected = apply_compiled_effect_graph_rgba_f32(
            mondrian_effects::EffectFloatFrameView::new(
                mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            FRAME_SEED,
        )
        .expect("complete CPU multi-frontier reference");
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&graph),
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare two-value CPU frontier");
        assert_eq!(prepared.cpu_nodes().len(), 2);
        assert_eq!(prepared.gpu_suffix().input_materializations().len(), 2);

        let frame_bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
        let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
            prepared.plan(),
            prepared.gpu_suffix(),
        )
        .expect("multi-frontier recording requirements");
        assert_eq!(requirements.upload_bytes(), frame_bytes * 2);
        assert_eq!(requirements.device_materializations(), 3);
        assert_eq!(requirements.device_bytes(), frame_bytes * 3);
        assert!(matches!(
            requirements.validate(HeterogeneousGpuResourceGrant::new(
                frame_bytes,
                requirements.device_bytes(),
                requirements.device_materializations(),
                frame_bytes,
            )),
            Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::UploadBytes,
                required,
                limit,
            }) if required == frame_bytes * 2 && limit == frame_bytes
        ));

        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        let completion = prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute two-value CPU frontier");
        assert_eq!(completion.boundary_values().len(), 2);
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");
        let completed = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("execute multi-frontier GPU join and read back");
        assert_eq!(completed.evidence().completed_uploads().len(), 2);
        assert_eq!(
            completed.evidence().recorded().recorded_device_materializations(),
            requirements.device_materializations()
        );
        assert_eq!(
            completed.evidence().recorded().recorded_device_bytes(),
            requirements.device_bytes()
        );
        for (actual, expected) in completed.frame().rgba_f32().data.iter().zip(expected.iter()) {
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 1.0e-4,
                    "channel {channel}: actual={} expected={}",
                    actual[channel],
                    expected[channel]
                );
            }
        }
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
    }

    #[tokio::test]
    async fn real_wgpu_channel_combiner_layer_joins_two_graph_values() {
        use mondrian_effects::{AuxiliaryRole, ChannelCombinerChannel, ChannelCombinerGrade};

        let grade = ChannelCombinerGrade::new(
            ChannelCombinerChannel::Green,
            ChannelCombinerChannel::Red,
            false,
            0.0,
            WORKING_SPACE.luminance_coefficients(),
        )
        .unwrap();
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter"),
            EffectRenderOp::ChannelCombiner { grade },
            AuxiliaryRole::Layer,
        );
    }

    #[tokio::test]
    async fn real_wgpu_set_matte_joins_two_graph_values() {
        use mondrian_effects::{AuxiliaryRole, SetMatteChannel, SetMatteGrade};
        let grade = SetMatteGrade {
            channel: SetMatteChannel::Luminance,
            invert: true,
            combine: false,
            ..Default::default()
        };
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter"),
            EffectRenderOp::SetMatte { grade },
            AuxiliaryRole::Layer,
        );
    }

    #[tokio::test]
    async fn real_wgpu_displacement_map_joins_two_graph_values() {
        use mondrian_effects::{
            AuxiliaryRole, DisplacementMapBehavior, DisplacementMapChannel, DisplacementMapGrade,
        };
        let grade = DisplacementMapGrade::new(
            [1.25, -0.75],
            [
                DisplacementMapChannel::Luminance,
                DisplacementMapChannel::Alpha,
            ],
            DisplacementMapBehavior::Stretch,
            true,
            false,
        )
        .unwrap();
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter"),
            EffectRenderOp::DisplacementMap { grade },
            AuxiliaryRole::Map,
        );
    }

    #[tokio::test]
    async fn real_wgpu_glass_joins_two_graph_values() {
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter"),
            EffectRenderOp::Glass {
                grade: Default::default(),
                lighting: None,
                projection: None,
            },
            mondrian_effects::AuxiliaryRole::Map,
        );
    }

    #[tokio::test]
    async fn real_wgpu_vector_blur_joins_two_graph_values() {
        use mondrian_effects::{
            AuxiliaryRole, VectorBlurGrade, VectorBlurProperty, VectorBlurType,
        };
        let grade = VectorBlurGrade::new(
            VectorBlurType::DirectionFading,
            8.0,
            30.0,
            1.0,
            VectorBlurProperty::Red,
            2.5,
            WORKING_SPACE.luminance_coefficients(),
        )
        .unwrap();
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter for Vector Blur parity"),
            EffectRenderOp::VectorBlur { grade },
            AuxiliaryRole::Map,
        );
    }

    #[tokio::test]
    async fn real_wgpu_camera_lens_blur_joins_two_graph_values() {
        use mondrian_effects::{AuxiliaryRole, CameraLensBlurGrade, CameraLensBlurParameters};
        let grade = CameraLensBlurGrade::new(CameraLensBlurParameters {
            radius: 9.0,
            rotation: 28.0,
            fringe: 125.0,
            ..Default::default()
        })
        .unwrap();
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter for Camera Lens Blur parity"),
            EffectRenderOp::CameraLensBlur { grade: Arc::new(grade) },
            AuxiliaryRole::Map,
        );
    }

    #[tokio::test]
    async fn real_wgpu_surface_map_joins_two_graph_values() {
        use mondrian_effects::surface_map::{SurfaceMapGrade, SurfaceParameters};
        let grade = SurfaceMapGrade::new(SurfaceParameters {
            offset: [EXTENT.width() as f32 * 0.5, EXTENT.height() as f32 * 0.5],
            radius: EXTENT.height() as f32 * 0.45,
            reflective: 65.,
            ..Default::default()
        })
        .unwrap();
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter for Surface Map parity"),
            EffectRenderOp::SurfaceMap { grade: Arc::new(grade) },
            mondrian_effects::AuxiliaryRole::Map,
        );
    }

    #[tokio::test]
    async fn real_wgpu_lighting_effects_joins_two_graph_values() {
        use mondrian_effects::lighting_effects::{
            BumpChannel, LightType, LightingGrade, LightingParameters,
        };
        use mondrian_effects::AuxiliaryRole;

        let mut parameters = LightingParameters::default();
        parameters.lights[0].enabled = true;
        parameters.lights[0].kind = LightType::Directional;
        parameters.surface.bump_height = -43.0;
        parameters.bump_channel = BumpChannel::Blue;
        let grade = LightingGrade::new(parameters).unwrap();
        assert_graph_local_auxiliary_parity(
            GpuContext::new().await.expect("real GPU adapter for Lighting Effects parity"),
            EffectRenderOp::LightingEffects { grade: Arc::new(grade) },
            AuxiliaryRole::Map,
        );
    }

    fn assert_graph_local_auxiliary_parity(
        context: Arc<GpuContext>,
        operation: EffectRenderOp,
        role: mondrian_effects::AuxiliaryRole,
    ) {
        let mut builder = EffectGraphBuilderState::new();
        let source = builder.source();
        let auxiliary =
            builder.add_unary_from(source, EffectRenderOp::GaussianBlur { radius: 1.0 });
        let sampling = match &operation {
            EffectRenderOp::SetMatte { grade } => grade.sampling(),
            EffectRenderOp::CameraLensBlur { grade } => grade.auxiliary_sampling(),
            _ => role.default_sampling(),
        };
        let output = builder.add_auxiliary_effect(source, auxiliary, operation, role, sampling);
        builder.set_current_output(output);
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        let pixels = test_input();
        let view = mondrian_effects::EffectFloatFrameView::new(
            EXTENT,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let expected = apply_compiled_effect_graph_rgba_f32(view, &graph, FRAME_SEED).unwrap();
        assert_ne!(expected.pixels(), &pixels);
        let completion = cpu_completion_with_gpu_node_count(Arc::clone(&graph), &pixels, 1);
        assert_eq!(completion.boundary_values().len(), 2);
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .unwrap();
        let actual = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .unwrap();
        let max_error = actual
            .frame()
            .rgba_f32()
            .data
            .iter()
            .flatten()
            .zip(expected.pixels().iter().flatten())
            .map(|(actual, expected)| {
                assert!(actual.is_finite() && expected.is_finite());
                (actual - expected).abs()
            })
            .fold(0.0f32, f32::max);
        eprintln!("graph-local {role:?} maximum absolute error = {max_error:.9e}");
        assert!(max_error <= 1.0e-4);
    }

    #[tokio::test]
    async fn real_wgpu_authored_fill_matte_matches_cpu() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping authored Fill matte test: no GPU adapter available");
            return;
        };
        let pixels = test_input();
        let input = mondrian_effects::EffectFloatFrameView::new(
            EXTENT,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let masks = [
            MaskComponent::new(
                "Outer".to_owned(),
                MaskEvaluation {
                    shape: MaskShape::Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: 0.8,
                        height: 1.0,
                        corner_radius: 0.0,
                    },
                    opacity: 0.75,
                    ..MaskEvaluation::default()
                },
            ),
            MaskComponent::new(
                "Cutout".to_owned(),
                MaskEvaluation {
                    shape: MaskShape::Ellipse {
                        center: glam::Vec2::new(0.5, 0.5),
                        radii: glam::Vec2::new(0.25, 0.35),
                    },
                    feather: 0.5,
                    mask_op: MaskOp::Subtract,
                    ..MaskEvaluation::default()
                },
            ),
        ];
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");
        for all_masks in [false, true] {
            let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Fill).unwrap();
            for (parameter, value) in [
                ("fill_mask", PropertyValue::Float(1.0)),
                (
                    "all_masks",
                    PropertyValue::Float(f32::from(u8::from(all_masks))),
                ),
                ("invert", PropertyValue::Bool(all_masks)),
                ("feather_x", PropertyValue::Float(1.25)),
                ("feather_y", PropertyValue::Float(0.5)),
                ("opacity", PropertyValue::Float(0.7)),
            ] {
                effect
                    .apply_property_mutation(PropertyMutation::SetStaticValue {
                        path: EffectType::Fill.property_path(parameter),
                        value,
                    })
                    .unwrap();
            }
            effect.instantiate_for_clip("Fill".to_owned());
            let graph = PreparedEffectProgram::prepare(&[effect], &masks, WORKING_SPACE)
                .unwrap()
                .evaluate(TimelineTime::ZERO)
                .unwrap();
            let expected = apply_compiled_effect_graph_rgba_f32(input, &graph, FRAME_SEED)
                .expect("authored Fill CPU reference");
            assert_ne!(expected.pixels(), &pixels);
            let route = crate::PreparedHeterogeneousEffectRoute::prepare(
                Arc::clone(&graph),
                EXTENT,
                generous_graph_budget(),
            )
            .expect("prepare authored Fill GPU continuation");
            let prepared = route.prepared_work();
            assert!(!prepared.cpu_nodes().is_empty());
            assert!(prepared.cpu_nodes().iter().all(|id| matches!(
                graph.graph().node(*id).unwrap().kind,
                mondrian_effects::EffectGraphNodeKind::MaskSource { .. }
            )));
            assert_eq!(
                prepared
                    .gpu_suffix()
                    .steps()
                    .iter()
                    .filter(|step| matches!(
                        step,
                        PreparedHeterogeneousGpuStep::Dispatch(
                            PreparedHeterogeneousGpuDispatch::FillMatte { .. }
                        )
                    ))
                    .count(),
                1
            );
            let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(
                8 * 1024 * 1024,
            ));
            session.bind_generation(GENERATION);
            let completion = prepared
                .execute_cpu_prefix_uncancelled(
                    &mut session,
                    GENERATION,
                    input,
                    FRAME_SEED,
                    WORKING_SPACE,
                )
                .expect("rasterize authored Fill mask frontier");
            let completed = runtime
                .execute_to_cpu(
                    request(&graph, generous_gpu_grant()),
                    completion,
                    &ExecutionCancellationToken::new(),
                    gpu_test_deadline(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                )
                .expect("execute authored Fill GPU continuation");
            let error = completed
                .frame()
                .rgba_f32()
                .data
                .iter()
                .flatten()
                .zip(expected.pixels().iter().flatten())
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f32, f32::max);
            eprintln!(
                "authored Fill matte all_masks={all_masks}, max absolute error = {error:.9e}"
            );
            assert!(error <= 1.0e-4);
            assert!(runtime.table.is_empty());
        }
    }

    #[tokio::test]
    async fn real_wgpu_cpu_mask_source_frontier_matches_all_gpu_mask_operations() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU Mask test: no GPU adapter available");
            return;
        };
        let input = test_input();
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");

        for mask_op in [
            MaskOp::Add,
            MaskOp::Subtract,
            MaskOp::Intersect,
            MaskOp::Difference,
        ] {
            for invert in [false, true] {
                let graph = gpu_mask_graph(invert, mask_op);
                let expected = apply_compiled_effect_graph_rgba_f32(
                    mondrian_effects::EffectFloatFrameView::new(
                        mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                        mondrian_effects::EffectValueFormat::new(
                            mondrian_effects::EffectWorkingPrecision::Float32,
                            mondrian_effects::EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &input,
                    ),
                    &graph,
                    FRAME_SEED,
                )
                .expect("complete CPU GPU-Mask reference");
                let capability = HeterogeneousGpuExecutionCapability::scene_linear_f32()
                    .expect("renderer capability");
                let prepared = PreparedHeterogeneousEffectWork::prepare(
                    Arc::clone(&graph),
                    capability.environment(),
                    capability.request(EXTENT, generous_graph_budget()),
                )
                .expect("prepare CPU MaskSource to GPU Mask route");
                assert_eq!(prepared.cpu_nodes().len(), 2);
                assert_eq!(prepared.gpu_suffix().input_materializations().len(), 2);
                let frame_bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
                let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
                    prepared.plan(),
                    prepared.gpu_suffix(),
                )
                .expect("GPU Mask recording requirements");
                assert_eq!(requirements.upload_bytes(), frame_bytes * 2);
                assert_eq!(requirements.device_materializations(), 3);
                assert_eq!(requirements.device_bytes(), frame_bytes * 3);
                assert!(matches!(
                    requirements.validate(HeterogeneousGpuResourceGrant::new(
                        requirements.upload_bytes(),
                        requirements.device_bytes(),
                        2,
                        frame_bytes,
                    )),
                    Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                        kind: HeterogeneousGpuResourceKind::DeviceMaterializations,
                        required: 3,
                        limit: 2,
                    })
                ));
                assert!(matches!(
                    prepared.gpu_suffix().steps().iter().find_map(|step| match step {
                        PreparedHeterogeneousGpuStep::Dispatch(dispatch) => Some(dispatch),
                        PreparedHeterogeneousGpuStep::Release { .. } => None,
                    }),
                    Some(PreparedHeterogeneousGpuDispatch::Mask {
                        invert: actual_invert,
                        mask_op: actual_op,
                        ..
                    }) if *actual_invert == invert && *actual_op == mask_op
                ));
                let mut session = EffectExecutionSession::new(
                    EffectExecutionSessionConfig::uncached(8 * 1024 * 1024),
                );
                session.bind_generation(GENERATION);
                let completion = prepared
                    .execute_cpu_prefix_uncancelled(
                        &mut session,
                        GENERATION,
                        mondrian_effects::EffectFloatFrameView::new(
                            EXTENT,
                            mondrian_effects::EffectValueFormat::new(
                                mondrian_effects::EffectWorkingPrecision::Float32,
                                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            ),
                            mondrian_core::ImageSampling::UNIT_SQUARE,
                            &input,
                        ),
                        FRAME_SEED,
                        WORKING_SPACE,
                    )
                    .expect("execute CPU MaskSource frontier");
                assert!(completion.evidence().transfers().iter().any(|transfer| {
                    transfer.format().domain() == EffectColorDomain::AlphaMask
                }));
                let completed = runtime
                    .execute_to_cpu(
                        request(&graph, generous_gpu_grant()),
                        completion,
                        &ExecutionCancellationToken::new(),
                        gpu_test_deadline(),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                    )
                    .expect("execute GPU Mask and read back");
                assert_eq!(completed.evidence().completed_uploads().len(), 2);
                assert_eq!(
                    completed.frame().descriptor().domain,
                    crate::ColorFrameDomain::Working
                );
                for (actual, expected) in
                    completed.frame().rgba_f32().data.iter().zip(expected.iter())
                {
                    for channel in 0..4 {
                        assert!(
                            (actual[channel] - expected[channel]).abs() <= 1.0e-4,
                            "{mask_op:?} invert={invert} channel {channel}: actual={} expected={}",
                            actual[channel],
                            expected[channel]
                        );
                    }
                }
                assert!(runtime.table.is_empty());
            }
        }
        assert!(!runtime.is_poisoned());
    }

    #[test]
    fn power_window_gpu_suffix_has_exact_domains_tokens_live_set_and_physical_admission() {
        let graph = gpu_power_window_graph();
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            graph,
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare Power Window heterogeneous route");
        assert_eq!(prepared.cpu_nodes().len(), 2, "two CPU MaskSource nodes");
        assert_eq!(prepared.gpu_suffix().input_materializations().len(), 3);
        let dispatches = prepared
            .gpu_suffix()
            .steps()
            .iter()
            .filter_map(|step| match step {
                PreparedHeterogeneousGpuStep::Dispatch(dispatch) => Some(dispatch),
                PreparedHeterogeneousGpuStep::Release { .. } => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(dispatches.len(), 3);
        // These branches are independent. Their authored node identities may
        // choose either topological order; the join must consume both exact
        // outputs and wait for both producer tokens in either case.
        let (original, corrected, correction_signal) = dispatches[..2]
            .iter()
            .find_map(|dispatch| match dispatch {
                PreparedHeterogeneousGpuDispatch::PointChain { input, output, signal, .. } => {
                    Some((*input, *output, *signal))
                }
                _ => None,
            })
            .expect("one correction branch before the join");
        let (combined_mask, mask_signal) = dispatches[..2]
            .iter()
            .find_map(|dispatch| match dispatch {
                PreparedHeterogeneousGpuDispatch::MaskCombine {
                    output,
                    signal,
                    mask_op: mondrian_effects::MaskCombineMode::Coverage(MaskOp::Difference),
                    ..
                } => Some((*output, *signal)),
                _ => None,
            })
            .expect("one Difference mask branch before the join");
        let PreparedHeterogeneousGpuDispatch::MatteMix { base, graded, matte, waits, .. } =
            dispatches[2]
        else {
            panic!("both independent branches must precede MatteMix");
        };
        assert_eq!(*base, original);
        assert_eq!(*graded, corrected);
        assert_eq!(*matte, combined_mask);
        assert!(waits.contains(&correction_signal));
        assert!(waits.contains(&mask_signal));

        let frame_bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
        let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
            prepared.plan(),
            prepared.gpu_suffix(),
        )
        .expect("Power Window recording requirements");
        assert_eq!(requirements.upload_bytes(), frame_bytes * 3);
        assert_eq!(requirements.device_materializations(), 6);
        assert_eq!(requirements.device_bytes(), frame_bytes * 6);
        assert!(matches!(
            requirements.validate(HeterogeneousGpuResourceGrant::new(
                requirements.upload_bytes(),
                requirements.device_bytes(),
                requirements.device_materializations() - 1,
                frame_bytes,
            )),
            Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::DeviceMaterializations,
                required: 6,
                limit: 5,
            })
        ));
    }

    #[tokio::test]
    async fn real_wgpu_power_window_mask_combine_and_matte_mix_match_cpu() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU Power Window test: no GPU adapter available");
            return;
        };
        let graph = gpu_power_window_graph();
        let input = test_input();
        let expected = apply_compiled_effect_graph_rgba_f32(
            mondrian_effects::EffectFloatFrameView::new(
                mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    mondrian_effects::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            FRAME_SEED,
        )
        .expect("complete CPU Power Window reference");
        let capability =
            HeterogeneousGpuExecutionCapability::scene_linear_f32().expect("renderer capability");
        let prepared = PreparedHeterogeneousEffectWork::prepare(
            Arc::clone(&graph),
            capability.environment(),
            capability.request(EXTENT, generous_graph_budget()),
        )
        .expect("prepare Power Window GPU continuation");
        let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
            prepared.plan(),
            prepared.gpu_suffix(),
        )
        .expect("Power Window recording requirements");
        let mut session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(8 * 1024 * 1024));
        session.bind_generation(GENERATION);
        let completion = prepared
            .execute_cpu_prefix_uncancelled(
                &mut session,
                GENERATION,
                mondrian_effects::EffectFloatFrameView::new(
                    EXTENT,
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                FRAME_SEED,
                WORKING_SPACE,
            )
            .expect("execute Power Window CPU frontier");
        assert_eq!(completion.evidence().transfers().len(), 3);
        assert_eq!(
            completion
                .evidence()
                .transfers()
                .iter()
                .filter(|transfer| transfer.format().domain() == EffectColorDomain::AlphaMask)
                .count(),
            2
        );
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");
        let completed = runtime
            .execute_to_cpu(
                request(&graph, generous_gpu_grant()),
                completion,
                &ExecutionCancellationToken::new(),
                gpu_test_deadline(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("execute GPU Power Window and read back");
        assert_eq!(
            completed.evidence().recorded().recorded_device_materializations(),
            requirements.device_materializations()
        );
        assert_eq!(
            completed.evidence().recorded().recorded_device_bytes(),
            requirements.device_bytes()
        );
        for ((actual, expected), source) in
            completed.frame().rgba_f32().data.iter().zip(expected.iter()).zip(input.iter())
        {
            for channel in 0..4 {
                assert!(
                    (actual[channel] - expected[channel]).abs() <= 1.0e-4,
                    "channel {channel}: actual={} expected={}",
                    actual[channel],
                    expected[channel]
                );
            }
            assert!(
                (actual[3] - source[3]).abs() <= 1.0e-6,
                "MatteMix must preserve programme alpha"
            );
        }
        assert!(
            runtime.table.is_empty(),
            "terminal live-set must close to output only"
        );
        assert!(!runtime.is_poisoned());
    }

    #[tokio::test]
    async fn real_wgpu_grain_color_match_agrees_with_cpu_for_every_criterion() {
        use mondrian_effects::{
            EffectColorDomainContract, EffectFloatFrameView, EffectGraphBuilderState,
            EffectRenderOp, GrainColorMatchMode, PreparedQualifier,
        };
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping grain color match test: no GPU adapter available");
            return;
        };
        let input = test_input();
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");
        let mut max_error = 0.0_f32;
        let mut intermediate = 0;
        for mode in GrainColorMatchMode::ALL {
            for invert in [false, true] {
                let Some(qualifier) = PreparedQualifier::new_color_match(
                    mode,
                    [0.35, 0.65, 0.48],
                    0.04,
                    0.35,
                    invert,
                    WORKING_SPACE,
                )
                .unwrap() else {
                    continue;
                };
                let mut builder = EffectGraphBuilderState::new();
                builder.append_unary(EffectRenderOp::GaussianBlur { radius: 1.0 });
                builder.append_unary_in_domain(
                    EffectRenderOp::Qualifier { qualifier: Arc::new(qualifier) },
                    EffectColorDomainContract {
                        input: EffectColorDomain::SceneLinearRgb,
                        output: EffectColorDomain::AlphaMask,
                    },
                );
                builder.append_unary_in_domain(
                    EffectRenderOp::MattePreview { invert: false },
                    EffectColorDomainContract {
                        input: EffectColorDomain::AlphaMask,
                        output: EffectColorDomain::SceneLinearRgb,
                    },
                );
                let graph =
                    mondrian_effects::compile_reference_render_graph(builder.finish()).unwrap();
                let source = EffectFloatFrameView::new(
                    EXTENT,
                    EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                );
                let expected =
                    apply_compiled_effect_graph_rgba_f32(source, &graph, FRAME_SEED).unwrap();
                let completed = runtime
                    .execute_to_cpu(
                        request(&graph, generous_gpu_grant()),
                        cpu_completion(Arc::clone(&graph), &input),
                        &ExecutionCancellationToken::new(),
                        gpu_test_deadline(),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                    )
                    .unwrap();
                for (actual, expected) in
                    completed.frame().rgba_f32().data.iter().zip(expected.pixels())
                {
                    intermediate += usize::from(expected[0] > 0.0 && expected[0] < 1.0);
                    for (x, y) in actual.iter().zip(expected) {
                        let error = (x - y).abs();
                        assert!(error <= 1.0e-4, "{mode:?} {invert}: {x} != {y}");
                        max_error = max_error.max(error);
                    }
                }
            }
        }
        assert!(intermediate > 0);
        eprintln!(
            "All grain color match projections and inversions: maximum error {max_error:.9e}"
        );
    }

    #[tokio::test]
    async fn real_wgpu_chroma_key_retains_alpha_mask_edges_in_a_mixed_graph() {
        use mondrian_effects::{
            EffectColorDomainContract, EffectFloatFrameView, EffectGraphBuilderState,
            EffectRenderOp, PreparedChromaKeyWorkbook,
        };
        let context = GpuContext::new().await.expect("GPU required for chroma key");
        assert!(matches!(
            context.adapter.get_info().device_type,
            wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
        ));
        let input = test_input();
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .unwrap();
        for level in ["none", "high"] {
            let mut builder = EffectGraphBuilderState::new();
            let colour = builder.append_unary(EffectRenderOp::GaussianBlur { radius: 1. });
            let keyer = PreparedChromaKeyWorkbook::new(
                mondrian_core::Color::from_hex(0x808080),
                0.15,
                0.3,
                51.,
                0.,
                level,
            )
            .unwrap();
            builder.append_unary_in_domain(
                EffectRenderOp::ChromaKeyWorkbook { keyer },
                EffectColorDomainContract {
                    input: EffectColorDomain::SceneLinearRgb,
                    output: EffectColorDomain::AlphaMask,
                },
            );
            let mask = builder.append_matte_feather(keyer.smoothing_feather_radius()).unwrap();
            let output = builder.add_mask(colour, mask, true, mondrian_effects::MaskOp::Add);
            builder.set_current_output(output);
            let graph = mondrian_effects::compile_reference_render_graph(builder.finish()).unwrap();
            let source = EffectFloatFrameView::new(
                EXTENT,
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            );
            let expected =
                apply_compiled_effect_graph_rgba_f32(source, &graph, FRAME_SEED).unwrap();
            assert!(expected.pixels().iter().any(|p| p[3] > 0. && p[3] < 1.));
            let nodes = if level == "none" { 2 } else { 3 };
            let completed = runtime
                .execute_to_cpu(
                    request(&graph, generous_gpu_grant()),
                    cpu_completion_with_gpu_node_count(Arc::clone(&graph), &input, nodes),
                    &ExecutionCancellationToken::new(),
                    gpu_test_deadline(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                )
                .unwrap();
            let actual = &completed.frame().rgba_f32().data;
            assert_eq!(actual.len(), expected.pixels().len());
            for (a, b) in actual.iter().zip(expected.pixels()) {
                for (x, y) in a.iter().zip(b) {
                    assert!((x - y).abs() <= 1e-4, "{level}: {a:?} != {b:?}");
                }
            }
            assert!(runtime.table.is_empty());
        }
    }

    #[tokio::test]
    async fn real_wgpu_qualifier_matches_cpu_for_hsl_3d_refinement_mask_and_preview() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU Qualifier test: no GPU adapter available");
            return;
        };
        let input = test_input();
        let mut runtime = HeterogeneousGpuContinuationRuntime::new(
            context,
            GpuColorFrameWgpuResourcePoolOptions::default(),
        )
        .expect("heterogeneous GPU runtime");
        let cases = [
            ("hsl", false, false, 0, 0.0, 1_u64, 0.0),
            ("three_dimensional", false, true, 1, 1.0, 4_u64, 0.0),
            ("three_dimensional", true, true, 1, 1.0, 4_u64, 0.0),
            ("three_dimensional", true, false, 0, 0.0, 1_u64, 100.0),
        ];

        for (
            mode,
            matte_preview,
            invert,
            denoise_radius,
            blur_radius,
            qualifier_passes,
            feather_radius,
        ) in cases
        {
            let graph = qualifier_graph(mode, matte_preview, invert, denoise_radius, blur_radius);
            let graph = if feather_radius > 0.0 {
                use mondrian_effects::{
                    EffectColorDomainContract, EffectGraphBuilderState, EffectGraphNodeKind,
                    EffectRenderOp,
                };
                let qualifier = graph
                    .graph()
                    .nodes
                    .iter()
                    .find_map(|node| match &node.kind {
                        EffectGraphNodeKind::DomainEffect {
                            op: op @ EffectRenderOp::Qualifier { .. },
                            domain_contract,
                            ..
                        } => Some((op.clone(), *domain_contract)),
                        _ => None,
                    })
                    .expect("authored qualifier");
                let mut builder = EffectGraphBuilderState::new();
                builder.append_unary(EffectRenderOp::GaussianBlur { radius: 2.0 });
                builder.append_unary_in_domain(qualifier.0, qualifier.1);
                builder.append_matte_feather(feather_radius).unwrap();
                builder.append_unary_in_domain(
                    EffectRenderOp::MattePreview { invert },
                    EffectColorDomainContract {
                        input: EffectColorDomain::AlphaMask,
                        output: EffectColorDomain::SceneLinearRgb,
                    },
                );
                mondrian_effects::compile_reference_render_graph(builder.finish())
                    .expect("feathered qualifier graph")
            } else {
                graph
            };
            let expected = apply_compiled_effect_graph_rgba_f32(
                mondrian_effects::EffectFloatFrameView::new(
                    mondrian_effects::EffectFrameExtent::new(EXTENT.width(), EXTENT.height()),
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                &graph,
                FRAME_SEED,
            )
            .expect("complete CPU Qualifier reference");
            let capability = HeterogeneousGpuExecutionCapability::scene_linear_f32()
                .expect("renderer capability");
            let prepared = PreparedHeterogeneousEffectWork::prepare(
                Arc::clone(&graph),
                capability.environment(),
                capability.request(EXTENT, generous_graph_budget()),
            )
            .expect("prepare GPU Qualifier route");
            assert_eq!(prepared.cpu_nodes().len(), 1);
            assert_eq!(
                prepared.gpu_suffix().node_ids().len(),
                2 + usize::from(feather_radius > 0.0)
            );
            let qualifier_dispatch = prepared
                .gpu_suffix()
                .steps()
                .iter()
                .find_map(|step| match step {
                    PreparedHeterogeneousGpuStep::Dispatch(
                        PreparedHeterogeneousGpuDispatch::Qualifier { qualifier, output, .. },
                    ) => Some((qualifier, output)),
                    _ => None,
                })
                .expect("Qualifier dispatch");
            assert_eq!(
                u64::from(qualifier_dispatch.0.gpu_pass_count()),
                qualifier_passes
            );
            assert_eq!(
                prepared
                    .plan()
                    .materialization(*qualifier_dispatch.1)
                    .expect("Qualifier output materialization")
                    .residency()
                    .format()
                    .domain(),
                EffectColorDomain::AlphaMask
            );

            let frame_bytes = u64::from(EXTENT.width()) * u64::from(EXTENT.height()) * 16;
            let requirements = HeterogeneousGpuRecordingRequirements::from_prepared(
                prepared.plan(),
                prepared.gpu_suffix(),
            )
            .expect("Qualifier recording requirements");
            let physical_outputs = qualifier_passes + 2 + 2 * u64::from(feather_radius > 0.0);
            assert_eq!(
                requirements.device_materializations(),
                physical_outputs,
                "admission must include upload, qualifier, feather output and scratch, and final mask or preview output"
            );
            assert_eq!(requirements.device_bytes(), frame_bytes * physical_outputs);
            if feather_radius > 0.0 {
                let extent = EffectFrameExtent::new(4096, 2160);
                let dci = PreparedHeterogeneousEffectWork::prepare(
                    Arc::clone(&graph),
                    capability.environment(),
                    capability.request(
                        extent,
                        EffectGraphExecutionBudget::new(2 << 30, 2 << 30, 2 << 30, 32, 64),
                    ),
                )
                .expect("DCI 4K footprint plan");
                let footprint = HeterogeneousGpuRecordingRequirements::from_prepared(
                    dci.plan(),
                    dci.gpu_suffix(),
                )
                .expect("DCI 4K footprint evidence");
                assert_eq!(footprint.device_materializations(), physical_outputs);
                let frame_bytes = 4096 * 2160 * 16;
                let feather_bytes = footprint.device_bytes() - frame_bytes * (qualifier_passes + 2);
                assert_eq!(feather_bytes, 283_115_520);
                eprintln!(
                    "Final matte feather DCI 4K output plus private scratch: {feather_bytes} bytes"
                );
            }
            assert!(matches!(
                requirements.validate(HeterogeneousGpuResourceGrant::new(
                    requirements.upload_bytes(),
                    requirements.device_bytes(),
                    requirements.device_materializations() - 1,
                    frame_bytes,
                )),
                Err(HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                    kind: HeterogeneousGpuResourceKind::DeviceMaterializations,
                    ..
                })
            ));

            let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(
                8 * 1024 * 1024,
            ));
            session.bind_generation(GENERATION);
            let completion = prepared
                .execute_cpu_prefix_uncancelled(
                    &mut session,
                    GENERATION,
                    mondrian_effects::EffectFloatFrameView::new(
                        EXTENT,
                        mondrian_effects::EffectValueFormat::new(
                            mondrian_effects::EffectWorkingPrecision::Float32,
                            mondrian_effects::EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &input,
                    ),
                    FRAME_SEED,
                    WORKING_SPACE,
                )
                .expect("execute Qualifier CPU frontier");
            let completed = runtime
                .execute_to_cpu(
                    request(&graph, generous_gpu_grant()),
                    completion,
                    &ExecutionCancellationToken::new(),
                    gpu_test_deadline(),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                )
                .expect("execute GPU Qualifier and read back");
            assert_eq!(
                completed.evidence().recorded().recorded_device_materializations(),
                requirements.device_materializations()
            );
            assert_eq!(
                completed.evidence().recorded().recorded_device_bytes(),
                requirements.device_bytes()
            );
            for (actual, expected) in completed.frame().rgba_f32().data.iter().zip(expected.iter())
            {
                for channel in 0..4 {
                    assert!(
                        (actual[channel] - expected[channel]).abs() <= 1.0e-4,
                        "mode={mode} preview={matte_preview} invert={invert} channel {channel}: actual={} expected={}",
                        actual[channel],
                        expected[channel]
                    );
                }
            }
            if matte_preview {
                assert!(completed.frame().rgba_f32().data.iter().all(|pixel| {
                    (pixel[0] - pixel[1]).abs() <= 1.0e-6
                        && (pixel[1] - pixel[2]).abs() <= 1.0e-6
                        && (pixel[3] - 1.0).abs() <= 1.0e-6
                }));
            }
            assert!(runtime.table.is_empty());
        }
        assert!(!runtime.is_poisoned());
    }

    #[tokio::test]
    async fn repeated_pre_submit_readback_rejection_leaves_table_empty_and_pool_bounded() {
        let Ok(context) = GpuContext::new().await else {
            eprintln!("skipping heterogeneous GPU rollback test: no GPU adapter available");
            return;
        };
        let pool = Arc::new(GpuColorFrameWgpuResourcePool::new(
            GpuColorFrameWgpuResourcePoolOptions::default(),
        ));
        let mut runtime =
            HeterogeneousGpuContinuationRuntime::with_resource_pool(context, Arc::clone(&pool))
                .expect("heterogeneous GPU runtime");
        let graph = tracer_graph();
        let input = test_input();
        let no_readback =
            HeterogeneousGpuResourceGrant::new(16 * 1024 * 1024, 16 * 1024 * 1024, 64, 0);
        let cancellation = ExecutionCancellationToken::new();

        let first = match runtime.execute_to_cpu(
            request(&graph, no_readback),
            cpu_completion(Arc::clone(&graph), &input),
            &cancellation,
            gpu_test_deadline(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        ) {
            Ok(_) => panic!("readback grant must fail before submission"),
            Err(error) => error,
        };
        assert!(matches!(
            first,
            HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::ReadbackBytes,
                ..
            }
        ));
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
        let after_first = pool.diagnostics();

        let second = match runtime.execute_to_cpu(
            request(&graph, no_readback),
            cpu_completion(Arc::clone(&graph), &input),
            &cancellation,
            gpu_test_deadline(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        ) {
            Ok(_) => panic!("repeated readback grant must fail before submission"),
            Err(error) => error,
        };
        assert!(matches!(
            second,
            HeterogeneousGpuContinuationError::ResourceGrantExceeded {
                kind: HeterogeneousGpuResourceKind::ReadbackBytes,
                ..
            }
        ));
        assert!(!runtime.is_poisoned());
        assert!(runtime.table.is_empty());
        let after_second = pool.diagnostics();
        assert_eq!(
            after_second.retained_resources,
            after_first.retained_resources
        );
        assert_eq!(after_second.retained_bytes, after_first.retained_bytes);
    }

    #[test]
    fn gpu_float_readback_contract_preserves_exact_samples_and_actual_alpha() {
        for (alpha, sample) in [
            (
                mondrian_core::ColorFrameAlpha::Opaque,
                [f32::MAX, -f32::MAX, -0.0, 1.0],
            ),
            (
                mondrian_core::ColorFrameAlpha::StraightCoverage,
                [16.0, -2.0, -0.0, 0.5],
            ),
            (
                mondrian_core::ColorFrameAlpha::StraightFloat,
                [16.0, -2.0, -0.0, 1.5],
            ),
            (
                mondrian_core::ColorFrameAlpha::PremultipliedFloat,
                [1.0, -2.0, -0.0, 0.0],
            ),
        ] {
            let frame = admit_gpu_readback_frame(
                sample.to_vec(),
                EffectFrameExtent::new(1, 1),
                alpha,
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("complete readback materializes its actual finite association");
            assert_eq!(frame.alpha(), alpha);
            assert_eq!(
                frame.pixels()[0].map(f32::to_bits),
                sample.map(f32::to_bits)
            );
        }
    }

    #[test]
    fn gpu_float_readback_contract_nonfinite_and_alpha_refusals_are_frame_errors() {
        let alpha = mondrian_core::ColorFrameAlpha::StraightCoverage;
        for lane in 0..4 {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut sample = [0.25, 0.5, 0.75, 0.5];
                sample[lane] = value;
                assert!(
                    matches!(admit_gpu_readback_frame(sample.to_vec(), EffectFrameExtent::new(1, 1), alpha, mondrian_core::ImageSampling::UNIT_SQUARE),
                    Err(HeterogeneousGpuContinuationError::FrameContract(mondrian_effects::EffectFloatFrameError::InvalidSample { index: 0, alpha: actual })) if actual == alpha)
                );
            }
        }
        for (alpha, value) in [
            (mondrian_core::ColorFrameAlpha::Opaque, 0.5),
            (mondrian_core::ColorFrameAlpha::StraightCoverage, 1.5),
        ] {
            assert!(
                matches!(admit_gpu_readback_frame(vec![0.25, 0.5, 0.75, value], EffectFrameExtent::new(1, 1), alpha, mondrian_core::ImageSampling::UNIT_SQUARE),
                Err(HeterogeneousGpuContinuationError::FrameContract(mondrian_effects::EffectFloatFrameError::InvalidSample { index: 0, alpha: actual })) if actual == alpha)
            );
        }
    }

    #[test]
    fn gpu_float_readback_contract_distinguishes_frame_extent_from_transport_remainder() {
        let alpha = mondrian_core::ColorFrameAlpha::StraightCoverage;
        assert!(matches!(
            admit_gpu_readback_frame(
                vec![0.25, 0.5, 0.75, 0.5],
                EffectFrameExtent::new(2, 1),
                alpha,
                mondrian_core::ImageSampling::UNIT_SQUARE
            ),
            Err(HeterogeneousGpuContinuationError::FrameContract(
                mondrian_effects::EffectFloatFrameError::ExtentMismatch { expected: 2, actual: 1 }
            ))
        ));
        assert!(matches!(
            admit_gpu_readback_frame(
                vec![0.25; 5],
                EffectFrameExtent::new(1, 1),
                alpha,
                mondrian_core::ImageSampling::UNIT_SQUARE
            ),
            Err(HeterogeneousGpuContinuationError::InvalidReadbackComponents { components: 5 })
        ));
    }

    #[test]
    fn gpu_float_readback_contract_allocation_refusal_remains_a_resource_error() {
        let error = gpu_readback_frame_error(
            mondrian_effects::EffectFloatFrameError::AllocationUnavailable {
                required_bytes: 16_384,
            },
        );
        assert!(matches!(error, HeterogeneousGpuContinuationError::ReadbackAllocationUnavailable { required_bytes: 16_384 }),
            "valid image storage unavailable after GPU completion is not an invalid sample or device error");
    }
}
