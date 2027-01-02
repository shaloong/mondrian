//! GPU-resident execution of one prepared visual frame.
//!
//! This Module is the renderer-owned Seam between product Adapters and the
//! lower-level color/compositor Implementations. It accepts already-resolved
//! working sources, typed non-color data textures, adjustments, and visual
//! transitions; records their complete working-space graph; and returns one
//! GPU-resident working frame. Decode, nested traversal, output encoding, and
//! publication remain Adapter responsibilities.

use std::sync::Arc;

use mondrian_core::types::{BlendMode, Color, ColorEngine};
use mondrian_core::WorkingColorSpace;
use mondrian_effects::{
    AuxiliaryPolicy, CompiledEffectGpuPipeline, CompiledEffectGpuPlan, EffectColorDomain,
};

use crate::{
    product_gpu_working_bytes_per_pixel, CpuColorFrame, CpuSourceColorFrame, GpuColorFrameHandle,
    GpuCompositeError, GpuCompositeLayer, GpuCompositeLayerSource, GpuCompositeRequest,
    GpuCompositingDiagnostics, GpuFrameCompositor, GpuSpatialAuxiliaryRaster,
    GpuWorkingFloatDecision, RenderColorStageDiagnostics, RenderColorTransformGpuOptions,
    RenderGpuCompositeGraphRecordError, RenderGpuEffectDomainRecordError,
    RenderGpuInputStageRuntimeRecordError, RenderGpuOutputBoundaryRuntime,
    RenderGpuOutputBoundaryRuntimeOwnedBackendContext, RenderInputTransform,
    PRODUCT_GPU_WORKING_FLOAT_DECISION,
};

/// Typed pixels or procedural values entering GPU visual execution.
#[derive(Clone)]
pub enum GpuVisualFrameSource {
    /// Decoded, coverage-normalized source interpreted by the shared GPU OCIO input stage.
    ColorManaged {
        /// Encoded or scene-linear source before the input transform.
        source: Arc<CpuSourceColorFrame>,
        /// Frozen source-to-working interpretation.
        transform: RenderInputTransform,
    },
    /// Immutable Media YUV planes interpreted by the same native-video/OCIO
    /// shader as Viewer compact input. Coverage remains straight.
    CompactYuv {
        /// Retained decoder planes, strides, bit depth and sampling metadata.
        frame: Arc<mondrian_media::CpuYuvFrame>,
        /// Frozen source-to-working interpretation.
        transform: RenderInputTransform,
    },
    /// Decoder-native source sampled by the device-bound shared platform importer.
    Native {
        /// Immutable Media native surface and decoded sampling/ownership facts.
        frame: Arc<mondrian_media::PreviewNativeDecodedFrame>,
        /// Frozen source color interpretation.
        source_color_space: mondrian_core::ColorSpace,
        /// Shared source-to-working GPU intent.
        transform: RenderInputTransform,
    },
    /// CPU working-linear color pixels uploaded without another color transform.
    Working(Arc<CpuColorFrame>),
    /// CPU RGBA numeric channels uploaded with `NonColorData + DataTexture` identity.
    ///
    /// The compositor is the only allowed bypass into a working-domain result;
    /// no OCIO stage may consume this source directly.
    DataTexture(Arc<CpuColorFrame>),
    /// An already materialized GPU working frame owned by the supplied frame table.
    GpuWorking(GpuColorFrameHandle),
    /// Procedural full-frame working-linear color.
    Solid(Color),
}

impl GpuVisualFrameSource {
    /// Actual source-grid dimensions. Procedural solids use the canvas grid.
    pub fn extent(&self, canvas_width: u32, canvas_height: u32) -> (u32, u32) {
        match self {
            Self::ColorManaged { source, .. } => {
                let descriptor = source.descriptor();
                (descriptor.width, descriptor.height)
            }
            Self::CompactYuv { frame, .. } => (frame.width, frame.height),
            Self::Native { frame, .. } => (frame.width, frame.height),
            Self::Working(frame) | Self::DataTexture(frame) => {
                let descriptor = frame.descriptor();
                (descriptor.width, descriptor.height)
            }
            Self::GpuWorking(frame) => {
                let descriptor = frame.descriptor();
                (descriptor.width, descriptor.height)
            }
            Self::Solid(_) => (canvas_width, canvas_height),
        }
    }
}

/// One resolved source branch before stack compositing.
#[derive(Clone)]
pub struct GpuVisualSourceLayer {
    /// Typed source payload.
    pub source: GpuVisualFrameSource,
    /// Straight-alpha opacity.
    pub opacity: f32,
    /// Canonical Timeline blend mode.
    pub blend_mode: BlendMode,
    /// Timeline affine transform.
    pub transform: [f32; 6],
    /// Exact homogeneous GPU Effect plan.
    pub effect_plan: Arc<CompiledEffectGpuPlan>,
    /// Source-local spatial chain. A spatial source uses an identity point plan.
    pub spatial_plan: Option<GpuVisualSpatialPlan>,
    /// Stable Timeline seed.
    pub frame_seed: i64,
}

/// Source-local spatial execution and its independent second pictures.
#[derive(Clone)]
pub struct GpuVisualSpatialPlan {
    /// Exact ordered Effect pipeline.
    pub pipeline: Arc<CompiledEffectGpuPipeline>,
    /// Frozen external rasters used by the pipeline.
    pub auxiliary: Vec<GpuVisualAuxiliaryInput>,
}

/// One frozen second-picture slot.
#[derive(Clone)]
pub struct GpuVisualAuxiliaryInput {
    /// Graph-declared slot index.
    pub slot: u32,
    /// Resolved working pixels or an explicit transparent boundary.
    pub picture: GpuVisualAuxiliaryPicture,
    /// Exact physical sampling of the retained picture.
    pub sampling: mondrian_core::ImageSampling,
    /// Registration relative to the primary grid.
    pub policy: AuxiliaryPolicy,
    /// Normalized affine transform for graph nodes that use it.
    pub transform: [f32; 6],
}

/// Storage of one independently resolved working-space second picture.
#[derive(Clone)]
pub enum GpuVisualAuxiliaryPicture {
    /// Frozen source decoded to CPU working pixels, pending upload.
    Cpu(Arc<CpuColorFrame>),
    /// Working texture already owned by this frame closure.
    Gpu(GpuColorFrameHandle),
    /// Transparent retime boundary on an admitted raster grid.
    Transparent {
        /// Actual raster width.
        width: u32,
        /// Actual raster height.
        height: u32,
    },
}

/// One input to a two-source visual transition.
#[derive(Clone)]
pub enum GpuVisualTransitionInput {
    /// Explicit transparent endpoint.
    Transparent,
    /// Independently prepared source endpoint.
    Source(Box<GpuVisualSourceLayer>),
}

/// Bottom-to-top visual graph element.
#[derive(Clone)]
pub enum GpuVisualFrameElement {
    /// Ordinary media, title, nested, or solid source.
    Source(Box<GpuVisualSourceLayer>),
    /// Full-frame adjustment over the lower accumulator.
    Adjustment {
        /// Exact homogeneous GPU Effect plan.
        effect_plan: Arc<CompiledEffectGpuPlan>,
        /// Authored adjustment opacity.
        opacity: f32,
        /// Authored adjustment pass policy.
        blend_policy: mondrian_effects::EffectPassBlendPolicy,
        /// Stable Timeline seed.
        frame_seed: i64,
    },
    /// Exact working-linear Cross Dissolve between independently prepared endpoints.
    CrossDissolve {
        /// Earlier endpoint.
        left: GpuVisualTransitionInput,
        /// Later endpoint.
        right: GpuVisualTransitionInput,
        /// Normalized interpolation coefficient.
        progress: f32,
    },
}

/// Logical demand for active GPU visual textures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuVisualFrameActiveTextureDemand {
    /// Conservative logical texture bytes, excluding driver padding.
    pub bytes: u64,
    /// Independently allocated textures.
    pub textures: u64,
}

impl GpuVisualFrameActiveTextureDemand {
    fn checked_add(
        &mut self,
        other: Self,
        stage: GpuVisualFrameActiveWorkingSetStage,
    ) -> Result<(), GpuVisualFrameActiveWorkingSetEstimateError> {
        self.bytes = self
            .bytes
            .checked_add(other.bytes)
            .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow { stage })?;
        self.textures = self
            .textures
            .checked_add(other.textures)
            .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow { stage })?;
        Ok(())
    }
}

/// Stable stage attribution for GPU visual active-resource evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVisualFrameActiveWorkingSetStage {
    /// Textures already retained by earlier child nodes in the same closure.
    RetainedClosure,
    /// CPU working or typed DataTexture uploads.
    SourceMaterialization,
    /// Source-domain and adjustment-domain intermediate textures.
    Effects,
    /// Independently materialized Transition endpoints and outputs.
    Transitions,
    /// Working accumulators and Adjustment blend outputs.
    WorkingComposite,
    /// Aggregate checked demand.
    Total,
}

/// Conservative active texture estimate before one visual node records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuVisualFrameActiveWorkingSetEstimate {
    /// Existing closure resources retained by the shared frame table.
    pub retained_closure: GpuVisualFrameActiveTextureDemand,
    /// New CPU/native source materialization textures.
    pub source_materialization: GpuVisualFrameActiveTextureDemand,
    /// New Effect-domain intermediates.
    pub effects: GpuVisualFrameActiveTextureDemand,
    /// New Transition intermediates.
    pub transitions: GpuVisualFrameActiveTextureDemand,
    /// New working-composite intermediates.
    pub working_composite: GpuVisualFrameActiveTextureDemand,
    total: GpuVisualFrameActiveTextureDemand,
}

impl GpuVisualFrameActiveWorkingSetEstimate {
    /// Aggregate active demand across existing closure residency and this node.
    pub const fn total(self) -> GpuVisualFrameActiveTextureDemand {
        self.total
    }
}

/// Failure to derive a checked GPU visual working-set estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GpuVisualFrameActiveWorkingSetEstimateError {
    /// Pixel, byte, texture, or aggregate arithmetic overflowed.
    #[error("GPU visual active working-set arithmetic overflowed in {stage:?}")]
    ArithmeticOverflow {
        /// First stage whose demand could not be represented.
        stage: GpuVisualFrameActiveWorkingSetStage,
    },
    /// The request carried invalid raster geometry.
    #[error("GPU visual frame dimensions must both be non-zero")]
    EmptyCanvas,
    /// A source chain cannot be admitted at the source grid.
    #[error("GPU visual spatial chain cannot run on its {width}x{height} source grid")]
    InvalidSpatialChain {
        /// Actual source width.
        width: u32,
        /// Actual source height.
        height: u32,
    },
    /// A spatial pipeline already includes any point stages in execution order.
    #[error("GPU visual source cannot carry both a spatial chain and a nonidentity point plan")]
    ConflictingSourceEffects,
    /// Spatial execution currently takes working-linear sources.
    #[error("GPU visual spatial chain requires the scene-linear effect domain")]
    UnsupportedSpatialDomain,
    /// Existing renderer frame-table residency could not be represented.
    #[error("GPU visual retained frame-table residency overflowed")]
    RetainedResidencyOverflow,
}

/// Hard owner-scoped grant for one GPU visual frame closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuVisualFrameExecutionResourceGrant {
    max_active_bytes: u64,
    max_active_textures: u64,
}

impl GpuVisualFrameExecutionResourceGrant {
    /// Construct exact logical-byte and texture-count limits.
    pub const fn new(max_active_bytes: u64, max_active_textures: u64) -> Self {
        Self { max_active_bytes, max_active_textures }
    }

    /// Maximum logical active texture bytes.
    pub const fn max_active_bytes(self) -> u64 {
        self.max_active_bytes
    }

    /// Maximum active texture resources.
    pub const fn max_active_textures(self) -> u64 {
        self.max_active_textures
    }

    fn admit(
        self,
        estimate: GpuVisualFrameActiveWorkingSetEstimate,
    ) -> Result<(), GpuVisualFrameActiveWorkingSetAdmissionError> {
        let required = estimate.total();
        if required.bytes > self.max_active_bytes || required.textures > self.max_active_textures {
            return Err(
                GpuVisualFrameActiveWorkingSetAdmissionError::GrantExceeded {
                    required_bytes: required.bytes,
                    granted_bytes: self.max_active_bytes,
                    required_textures: required.textures,
                    granted_textures: self.max_active_textures,
                },
            );
        }
        Ok(())
    }
}

impl Default for GpuVisualFrameExecutionResourceGrant {
    fn default() -> Self {
        Self::new(u64::MAX, u64::MAX)
    }
}

/// Failure to admit one complete GPU visual node before recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GpuVisualFrameActiveWorkingSetAdmissionError {
    /// The exact estimate could not be represented.
    #[error(transparent)]
    Estimate(#[from] GpuVisualFrameActiveWorkingSetEstimateError),
    /// The frozen owner grant cannot cover this node plus retained children.
    #[error(
        "GPU visual active working set requires {required_bytes} bytes across {required_textures} textures, but the owner grants {granted_bytes} bytes across {granted_textures} textures"
    )]
    GrantExceeded {
        /// Required logical bytes.
        required_bytes: u64,
        /// Granted logical bytes.
        granted_bytes: u64,
        /// Required texture resources.
        required_textures: u64,
        /// Granted texture resources.
        granted_textures: u64,
    },
}

/// Immutable request for one GPU-resident prepared visual frame.
pub struct GpuVisualFrameRequest<'a> {
    /// Output canvas width.
    pub width: u32,
    /// Output canvas height.
    pub height: u32,
    /// Linear working identity shared by every color source and result.
    pub working_color_space: WorkingColorSpace,
    /// Stock color engine used only for explicit external Effect domains.
    pub color_engine: ColorEngine,
    /// Bottom-to-top graph elements.
    pub elements: &'a [GpuVisualFrameElement],
}

/// Evidence returned for one recorded GPU visual frame.
#[derive(Debug)]
pub struct GpuVisualFrameRecord {
    /// GPU-resident working result retained in the shared frame table.
    pub output: GpuColorFrameHandle,
    /// Compact source branches that completed shared YUV/OCIO materialization.
    pub compact_yuv_sources: u64,
    /// Product working-format decision shared with Viewer execution.
    pub working_float_decision: GpuWorkingFloatDecision,
    /// GPU compositor path evidence.
    pub compositing_diagnostics: GpuCompositingDiagnostics,
    /// Explicit OCIO stage evidence. DataTexture input bypasses contribute zero stages.
    pub color_stage_diagnostics: RenderColorStageDiagnostics,
    /// External-domain adjustment passes interleaved into the stack.
    pub external_adjustment_passes: u64,
    /// Frozen active-resource admission that authorized recording.
    pub active_working_set: GpuVisualFrameActiveWorkingSetEstimate,
}

/// Failure while recording a GPU visual frame.
#[derive(Debug, thiserror::Error)]
pub enum GpuVisualFrameExecutionError {
    /// Active GPU residency could not be admitted before recording.
    #[error(transparent)]
    ActiveWorkingSet(#[from] GpuVisualFrameActiveWorkingSetAdmissionError),
    /// Source/transition working compositing failed.
    #[error("GPU visual source composite failed: {0}")]
    Composite(#[from] GpuCompositeError),
    /// Native source failed the exact platform/sampling/color import contract.
    #[error(transparent)]
    NativeImport(#[from] crate::GpuNativeDecodedFrameImportError),
    /// Compact decoded planes failed the shared video/color materialization contract.
    #[error("GPU visual compact YUV materialization failed: {0}")]
    CompactYuv(String),
    /// Shared GPU source-to-working input transform failed.
    #[error("GPU visual input color stage failed: {0:?}")]
    InputColor(Box<RenderGpuInputStageRuntimeRecordError>),
    /// A frozen second picture could not be uploaded.
    #[error("GPU visual auxiliary upload failed: {0:?}")]
    AuxiliaryUpload(Box<crate::RenderGpuWorkingFrameUploadError>),
    /// A source Effect required an external color-domain round trip that failed.
    #[error("GPU visual source Effect-domain execution failed: {0:?}")]
    SourceEffectDomain(Box<RenderGpuEffectDomainRecordError>),
    /// Final stack/adjustment graph recording failed.
    #[error("GPU visual composite graph failed: {0:?}")]
    CompositeGraph(Box<RenderGpuCompositeGraphRecordError>),
    /// Actual GPU working storage disagreed with the policy used for admission.
    #[error("GPU visual working output must use {expected:?}, got {actual:?}")]
    WorkingFloatPolicyMismatch {
        /// Policy-selected format.
        expected: crate::GpuColorFrameTextureFormat,
        /// Actual recorded output format.
        actual: crate::GpuColorFrameTextureFormat,
    },
}

/// Long-lived renderer Implementation for prepared GPU visual frames.
///
/// Frame ids, OCIO caches, and texture ownership remain in the caller-supplied
/// [`crate::color::GpuColorExecutionSession`] so this executor composes directly with
/// Viewer or Export output stages without an intermediate transfer.
pub struct GpuVisualFrameExecutor {
    compositor: GpuFrameCompositor,
    resource_grant: GpuVisualFrameExecutionResourceGrant,
    cpu_yuv: parking_lot::Mutex<
        Option<(
            crate::GpuNativeYuvDecoder,
            crate::cpu_yuv::QueueCpuYuvUploadRuntime,
        )>,
    >,
}

impl GpuVisualFrameExecutor {
    /// Swap a frame owner's active grant between submitted turns. Detached
    /// stage execution deducts the parent's live images before recording.
    pub fn replace_resource_grant(
        &mut self,
        grant: GpuVisualFrameExecutionResourceGrant,
    ) -> GpuVisualFrameExecutionResourceGrant {
        std::mem::replace(&mut self.resource_grant, grant)
    }

    /// Create the retained compositor pipelines for one device lifetime.
    pub fn new(
        device: &wgpu::Device,
    ) -> Result<Self, crate::GpuColorFrameBindGroupCacheKeyAllocationError> {
        Self::with_resource_grant(device, GpuVisualFrameExecutionResourceGrant::default())
    }

    /// Create a retained executor with a hard closure-wide active texture grant.
    pub fn with_resource_grant(
        device: &wgpu::Device,
        resource_grant: GpuVisualFrameExecutionResourceGrant,
    ) -> Result<Self, crate::GpuColorFrameBindGroupCacheKeyAllocationError> {
        Ok(Self {
            compositor: GpuFrameCompositor::new(device)?,
            resource_grant,
            cpu_yuv: parking_lot::Mutex::new(None),
        })
    }

    /// Release frame-local uniform slots after the caller has submitted all
    /// commands that reference them.
    pub fn clear_frame_resources(&self) {
        self.compositor.clear_frame_resources();
        if let Some((_, uploads)) = self.cpu_yuv.lock().as_ref() {
            uploads.clear_frame();
        }
    }

    /// Record a temporal picture in the visual owner's resource table. The
    /// returned root can be sampled by a later node on the same queue.
    #[allow(clippy::too_many_arguments)]
    pub fn record_temporal_picture(
        &self,
        session: &mut crate::color::GpuColorExecutionSession,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        schedule: &mondrian_effects::PreparedEffectTemporalGpuExecution,
        frames: &mut dyn mondrian_effects::EffectTemporalFrameProvider,
        auxiliary: &mut dyn mondrian_effects::EffectTemporalAuxiliaryProvider,
        working_color_space: WorkingColorSpace,
        deadline: std::time::Instant,
        cancellation: &mondrian_core::ExecutionCancellationToken,
        resident_auxiliary: &[crate::temporal_gpu::TemporalGpuResidentAuxiliary],
    ) -> Result<(GpuColorFrameHandle, usize), crate::temporal_gpu::TemporalGpuExecutionError> {
        let runtime = session.runtime_mut();
        let pool = runtime.resource_pool();
        let (table, ids) = runtime.frame_table_and_ids_mut();
        crate::temporal_gpu::record_resident_temporal_root(
            crate::temporal_gpu::TemporalGpuDevice {
                device,
                queue,
                compositor: &self.compositor,
                ids,
                table,
                resource_pool: &pool,
            },
            encoder,
            schedule,
            frames,
            auxiliary,
            working_color_space,
            deadline,
            cancellation,
            self.resource_grant,
            resident_auxiliary,
        )
    }

    /// Record a complete working-space visual graph without readback.
    pub fn record(
        &self,
        session: &mut crate::color::GpuColorExecutionSession,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        native_import: Option<&mut crate::NativeVideoImportRuntime>,
        request: GpuVisualFrameRequest<'_>,
    ) -> Result<GpuVisualFrameRecord, GpuVisualFrameExecutionError> {
        self.record_inner(
            session,
            device,
            queue,
            encoder,
            native_import,
            request,
            false,
        )
    }

    /// Record the entering value of one Effect on its own source grid.
    #[allow(clippy::too_many_arguments)]
    pub fn record_effect_input(
        &self,
        session: &mut crate::color::GpuColorExecutionSession,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        native_import: Option<&mut crate::NativeVideoImportRuntime>,
        request: GpuVisualFrameRequest<'_>,
    ) -> Result<GpuVisualFrameRecord, GpuVisualFrameExecutionError> {
        self.record_inner(
            session,
            device,
            queue,
            encoder,
            native_import,
            request,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_inner(
        &self,
        session: &mut crate::color::GpuColorExecutionSession,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        mut native_import: Option<&mut crate::NativeVideoImportRuntime>,
        request: GpuVisualFrameRequest<'_>,
        effect_input: bool,
    ) -> Result<GpuVisualFrameRecord, GpuVisualFrameExecutionError> {
        let runtime = session.runtime_mut();
        let mut retained_textures = u64::try_from(runtime.frame_table().len()).map_err(|_| {
            GpuVisualFrameActiveWorkingSetAdmissionError::Estimate(
                GpuVisualFrameActiveWorkingSetEstimateError::RetainedResidencyOverflow,
            )
        })?;
        let mut retained_bytes = runtime.frame_table().logical_texture_bytes().ok_or(
            GpuVisualFrameActiveWorkingSetAdmissionError::Estimate(
                GpuVisualFrameActiveWorkingSetEstimateError::RetainedResidencyOverflow,
            ),
        )?;
        if let Some((_, uploads)) = self.cpu_yuv.lock().as_ref() {
            let (bytes, textures) = uploads
                .retained_plane_demand()
                .map_err(|error| GpuVisualFrameExecutionError::CompactYuv(error.to_string()))?;
            retained_bytes = retained_bytes
                .checked_add(bytes)
                .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::RetainedResidencyOverflow)
                .map_err(GpuVisualFrameActiveWorkingSetAdmissionError::from)?;
            retained_textures = retained_textures
                .checked_add(textures)
                .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::RetainedResidencyOverflow)
                .map_err(GpuVisualFrameActiveWorkingSetAdmissionError::from)?;
        }
        let retained = GpuVisualFrameActiveTextureDemand {
            bytes: retained_bytes,
            textures: retained_textures,
        };
        let active_working_set = if effect_input {
            let [GpuVisualFrameElement::Source(source)] = request.elements else {
                return Err(GpuCompositeError::SpatialChainFailed {
                    pass: "effect_input",
                    detail: "historical Effect input requires one source".into(),
                }
                .into());
            };
            estimate_effect_input(&request, source, retained)
        } else {
            estimate_gpu_visual_frame_active_working_set(&request, retained)
        }
        .map_err(GpuVisualFrameActiveWorkingSetAdmissionError::from)?;
        self.resource_grant.admit(active_working_set)?;
        let mut prepared = Vec::with_capacity(request.elements.len());
        let mut compositing_diagnostics = GpuCompositingDiagnostics::default();
        let mut color_stage_diagnostics = RenderColorStageDiagnostics::default();

        for element in request.elements {
            match element {
                GpuVisualFrameElement::Source(source) => {
                    prepared.push(PreparedElement::Source(self.prepare_source(
                        runtime,
                        device,
                        queue,
                        encoder,
                        native_import.as_deref_mut(),
                        &request,
                        source,
                        &mut compositing_diagnostics,
                        &mut color_stage_diagnostics,
                    )?));
                }
                GpuVisualFrameElement::Adjustment {
                    effect_plan,
                    opacity,
                    blend_policy,
                    frame_seed,
                } => {
                    if (effect_plan.is_identity()
                        && *blend_policy == mondrian_effects::EffectPassBlendPolicy::Mix)
                        || opacity.clamp(0.0, 1.0) == 0.0
                    {
                        continue;
                    }
                    prepared.push(PreparedElement::Adjustment {
                        effect_plan: Arc::clone(effect_plan),
                        opacity: *opacity,
                        blend_policy: *blend_policy,
                        frame_seed: *frame_seed,
                    });
                }
                GpuVisualFrameElement::CrossDissolve { left, right, progress } => {
                    let left = self.record_transition_input(
                        runtime,
                        device,
                        queue,
                        encoder,
                        native_import.as_deref_mut(),
                        &request,
                        left,
                        &mut compositing_diagnostics,
                        &mut color_stage_diagnostics,
                    )?;
                    let right = self.record_transition_input(
                        runtime,
                        device,
                        queue,
                        encoder,
                        native_import.as_deref_mut(),
                        &request,
                        right,
                        &mut compositing_diagnostics,
                        &mut color_stage_diagnostics,
                    )?;
                    let dissolved = runtime.record_wgpu_cross_dissolve(
                        &self.compositor,
                        device,
                        queue,
                        encoder,
                        &left,
                        &right,
                        *progress,
                        request.working_color_space,
                    )?;
                    compositing_diagnostics.accumulate(dissolved.diagnostics);
                    prepared.push(PreparedElement::Source(PreparedSourceLayer {
                        source: GpuVisualFrameSource::GpuWorking(dissolved.output),
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        transform: IDENTITY_AFFINE,
                        effect_plan: None,
                        spatial_plan: None,
                        auxiliary: Vec::new(),
                        frame_seed: 0,
                    }));
                }
            }
        }

        if effect_input {
            let [PreparedElement::Source(source)] = prepared.as_slice() else {
                unreachable!("the effect input request admitted exactly one source")
            };
            let input = match &source.source {
                GpuVisualFrameSource::GpuWorking(frame) => frame.clone(),
                GpuVisualFrameSource::Working(frame) => {
                    let record = runtime.upload_wgpu_working_frame(device, queue, frame).map_err(
                        |error| GpuVisualFrameExecutionError::AuxiliaryUpload(Box::new(error)),
                    )?;
                    color_stage_diagnostics.accumulate(record.stage_diagnostics);
                    record.output
                }
                GpuVisualFrameSource::Solid(color) => {
                    runtime
                        .record_wgpu_solid_source(
                            &self.compositor,
                            device,
                            queue,
                            encoder,
                            request.width,
                            request.height,
                            request.working_color_space,
                            *color,
                        )?
                        .output
                }
                _ => {
                    return Err(GpuCompositeError::SpatialChainFailed {
                        pass: "effect_input",
                        detail: "historical Effect source has no working picture".into(),
                    }
                    .into())
                }
            };
            let output = if let Some(pipeline) = &source.spatial_plan {
                let record = runtime.record_wgpu_spatial_effect_input(
                    &self.compositor,
                    device,
                    queue,
                    encoder,
                    &input,
                    pipeline,
                    source.frame_seed,
                    &source.auxiliary_bindings(),
                )?;
                compositing_diagnostics.accumulate(record.diagnostics);
                record.output
            } else if let Some(plan) = &source.effect_plan {
                runtime.record_wgpu_point_effect_input(
                    &self.compositor,
                    device,
                    queue,
                    encoder,
                    &input,
                    plan,
                    source.frame_seed,
                )?
            } else {
                input
            };
            return Ok(GpuVisualFrameRecord {
                output,
                compact_yuv_sources: u64::from(matches!(
                    request.elements,
                    [GpuVisualFrameElement::Source(source)]
                        if matches!(source.source, GpuVisualFrameSource::CompactYuv { .. })
                )),
                working_float_decision: PRODUCT_GPU_WORKING_FLOAT_DECISION,
                compositing_diagnostics,
                color_stage_diagnostics,
                external_adjustment_passes: 0,
                active_working_set,
            });
        }

        let layers = prepared.iter().map(PreparedElement::as_composite_layer).collect::<Vec<_>>();
        let spatial_plans = prepared
            .iter()
            .map(|element| match element {
                PreparedElement::Source(source) => source.spatial_plan.as_deref(),
                PreparedElement::Adjustment { .. } => None,
            })
            .collect::<Vec<_>>();
        let auxiliary = prepared
            .iter()
            .map(|element| match element {
                PreparedElement::Source(source) => source.auxiliary_bindings(),
                PreparedElement::Adjustment { .. } => Vec::new(),
            })
            .collect::<Vec<_>>();
        let auxiliary_groups = if auxiliary.iter().any(|group| !group.is_empty()) {
            auxiliary.iter().map(Vec::as_slice).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let graph = runtime
            .record_wgpu_composite_graph_with_auxiliary(
                &self.compositor,
                device,
                queue,
                encoder,
                GpuCompositeRequest {
                    width: request.width,
                    height: request.height,
                    working_color_space: request.working_color_space,
                    layers: &layers,
                },
                &spatial_plans,
                &auxiliary_groups,
                request.color_engine,
                RenderColorTransformGpuOptions::default(),
            )
            .map_err(|error| GpuVisualFrameExecutionError::CompositeGraph(Box::new(error)))?;
        compositing_diagnostics.accumulate(graph.compositing_diagnostics);
        color_stage_diagnostics.accumulate(graph.color_stage_diagnostics);
        let expected = PRODUCT_GPU_WORKING_FLOAT_DECISION.format().texture_format();
        let actual = graph.output.texture_format();
        if actual != expected {
            return Err(GpuVisualFrameExecutionError::WorkingFloatPolicyMismatch {
                expected,
                actual,
            });
        }
        Ok(GpuVisualFrameRecord {
            output: graph.output,
            compact_yuv_sources: request
                .elements
                .iter()
                .map(|element| match element {
                    GpuVisualFrameElement::Source(source) => u64::from(matches!(
                        source.source,
                        GpuVisualFrameSource::CompactYuv { .. }
                    )),
                    GpuVisualFrameElement::CrossDissolve { left, right, .. } => [left, right]
                        .iter()
                        .map(|input| match input {
                            GpuVisualTransitionInput::Source(source) => u64::from(matches!(
                                source.source,
                                GpuVisualFrameSource::CompactYuv { .. }
                            )),
                            GpuVisualTransitionInput::Transparent => 0,
                        })
                        .sum(),
                    GpuVisualFrameElement::Adjustment { .. } => 0,
                })
                .sum(),
            working_float_decision: PRODUCT_GPU_WORKING_FLOAT_DECISION,
            compositing_diagnostics,
            color_stage_diagnostics,
            external_adjustment_passes: graph.external_adjustment_passes,
            active_working_set,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_source(
        &self,
        runtime: &mut RenderGpuOutputBoundaryRuntime,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        native_import: Option<&mut crate::NativeVideoImportRuntime>,
        request: &GpuVisualFrameRequest<'_>,
        source: &GpuVisualSourceLayer,
        compositing_diagnostics: &mut GpuCompositingDiagnostics,
        color_stage_diagnostics: &mut RenderColorStageDiagnostics,
    ) -> Result<PreparedSourceLayer, GpuVisualFrameExecutionError> {
        let prepared_source = match &source.source {
            GpuVisualFrameSource::ColorManaged { source, transform } => {
                let record = runtime
                    .record_wgpu_input_stage_owned_backend(
                        transform,
                        source,
                        RenderColorTransformGpuOptions::default(),
                        RenderGpuOutputBoundaryRuntimeOwnedBackendContext {
                            device,
                            queue,
                            encoder,
                            load_op: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        },
                    )
                    .map_err(|error| GpuVisualFrameExecutionError::InputColor(Box::new(error)))?;
                color_stage_diagnostics.accumulate(record.stage_diagnostics);
                GpuVisualFrameSource::GpuWorking(record.materialized.output)
            }
            GpuVisualFrameSource::Native { frame, source_color_space, transform } => {
                let native = native_import.ok_or_else(|| {
                    crate::GpuNativeDecodedFrameImportError::BackendRejected {
                        reason: "native visual source has no device-bound import runtime"
                            .to_owned(),
                    }
                })?;
                let execution = runtime.import_native_frame(
                    native,
                    *source_color_space,
                    transform,
                    mondrian_core::Resolution { width: frame.width, height: frame.height },
                    frame,
                )?;
                color_stage_diagnostics.accumulate(execution.stage_diagnostics);
                GpuVisualFrameSource::GpuWorking(execution.result)
            }
            GpuVisualFrameSource::CompactYuv { frame, transform } => {
                let mut owner = self.cpu_yuv.lock();
                let (decoder, uploads) = owner.get_or_insert_with(|| {
                    (
                        crate::GpuNativeYuvDecoder::new(device),
                        crate::cpu_yuv::QueueCpuYuvUploadRuntime::default(),
                    )
                });
                let record = crate::cpu_yuv::record_cpu_yuv_frame(
                    decoder,
                    uploads,
                    frame,
                    transform,
                    frame.width,
                    frame.height,
                    runtime,
                    device,
                    queue,
                    encoder,
                )
                .map_err(|error| GpuVisualFrameExecutionError::CompactYuv(error.to_string()))?;
                color_stage_diagnostics.accumulate(record.stage_diagnostics);
                GpuVisualFrameSource::GpuWorking(record.output)
            }
            GpuVisualFrameSource::Solid(color) if source.spatial_plan.is_some() => {
                let record = runtime.record_wgpu_solid_source(
                    &self.compositor,
                    device,
                    queue,
                    encoder,
                    request.width,
                    request.height,
                    request.working_color_space,
                    *color,
                )?;
                GpuVisualFrameSource::GpuWorking(record.output)
            }
            other => other.clone(),
        };
        if source.effect_plan.is_identity()
            || source.effect_plan.processing_domain() == EffectColorDomain::SceneLinearRgb
        {
            let auxiliary = prepare_visual_auxiliary_inputs(
                source.spatial_plan.as_ref(),
                request.working_color_space,
                &self.compositor,
                runtime,
                device,
                queue,
                encoder,
                color_stage_diagnostics,
            )?;
            return Ok(PreparedSourceLayer {
                source: prepared_source,
                opacity: source.opacity,
                blend_mode: source.blend_mode,
                transform: source.transform,
                effect_plan: (!source.effect_plan.is_identity())
                    .then(|| Arc::clone(&source.effect_plan)),
                spatial_plan: source.spatial_plan.as_ref().map(|plan| Arc::clone(&plan.pipeline)),
                auxiliary,
                frame_seed: source.frame_seed,
            });
        }

        let (source_width, source_height) = source.source.extent(request.width, request.height);
        let source_layer = PreparedSourceLayer {
            source: prepared_source,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            transform: IDENTITY_AFFINE,
            effect_plan: None,
            spatial_plan: None,
            auxiliary: Vec::new(),
            frame_seed: source.frame_seed,
        };
        let source_composite_layer = source_layer.as_composite_layer();
        let materialized = runtime.record_wgpu_working_composite(
            &self.compositor,
            device,
            queue,
            encoder,
            GpuCompositeRequest {
                width: source_width,
                height: source_height,
                working_color_space: request.working_color_space,
                layers: std::slice::from_ref(&source_composite_layer),
            },
            &[],
        )?;
        compositing_diagnostics.accumulate(materialized.diagnostics);
        let effect = runtime
            .record_wgpu_effect_domain_round_trip(
                &self.compositor,
                &source.effect_plan,
                &materialized.output,
                request.color_engine.clone(),
                source.frame_seed,
                RenderColorTransformGpuOptions::default(),
                RenderGpuOutputBoundaryRuntimeOwnedBackendContext {
                    device,
                    queue,
                    encoder,
                    load_op: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                },
            )
            .map_err(|error| GpuVisualFrameExecutionError::SourceEffectDomain(Box::new(error)))?;
        color_stage_diagnostics.accumulate(effect.to_processing.stage_diagnostics);
        color_stage_diagnostics.accumulate(effect.to_working.stage_diagnostics);
        Ok(PreparedSourceLayer {
            source: GpuVisualFrameSource::GpuWorking(effect.to_working.materialized.output),
            opacity: source.opacity,
            blend_mode: source.blend_mode,
            transform: source.transform,
            effect_plan: None,
            spatial_plan: None,
            auxiliary: Vec::new(),
            frame_seed: source.frame_seed,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn record_transition_input(
        &self,
        runtime: &mut RenderGpuOutputBoundaryRuntime,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        native_import: Option<&mut crate::NativeVideoImportRuntime>,
        request: &GpuVisualFrameRequest<'_>,
        input: &GpuVisualTransitionInput,
        compositing_diagnostics: &mut GpuCompositingDiagnostics,
        color_stage_diagnostics: &mut RenderColorStageDiagnostics,
    ) -> Result<GpuColorFrameHandle, GpuVisualFrameExecutionError> {
        let prepared = match input {
            GpuVisualTransitionInput::Transparent => None,
            GpuVisualTransitionInput::Source(source) => Some(self.prepare_source(
                runtime,
                device,
                queue,
                encoder,
                native_import,
                request,
                source,
                compositing_diagnostics,
                color_stage_diagnostics,
            )?),
        };
        let layers = prepared
            .as_ref()
            .map(PreparedSourceLayer::as_composite_layer)
            .into_iter()
            .collect::<Vec<_>>();
        let spatial_plan = prepared.as_ref().and_then(|source| source.spatial_plan.as_deref());
        let auxiliary = prepared
            .as_ref()
            .map(PreparedSourceLayer::auxiliary_bindings)
            .unwrap_or_default();
        let auxiliary_group = [auxiliary.as_slice()];
        let frame = runtime.record_wgpu_working_composite_with_auxiliary(
            &self.compositor,
            device,
            queue,
            encoder,
            GpuCompositeRequest {
                width: request.width,
                height: request.height,
                working_color_space: request.working_color_space,
                layers: &layers,
            },
            if spatial_plan.is_some() {
                std::slice::from_ref(&spatial_plan)
            } else {
                &[]
            },
            if auxiliary.is_empty() {
                &[]
            } else {
                &auxiliary_group
            },
        )?;
        compositing_diagnostics.accumulate(frame.diagnostics);
        Ok(frame.output)
    }
}

fn estimate_effect_input(
    request: &GpuVisualFrameRequest<'_>,
    source: &GpuVisualSourceLayer,
    retained: GpuVisualFrameActiveTextureDemand,
) -> Result<GpuVisualFrameActiveWorkingSetEstimate, GpuVisualFrameActiveWorkingSetEstimateError> {
    let mut estimate =
        GpuVisualFrameActiveWorkingSetEstimate { retained_closure: retained, ..Default::default() };
    estimate_visual_source(request, source, &mut estimate)?;
    let (width, height) = source.source.extent(request.width, request.height);
    let stage = GpuVisualFrameActiveWorkingSetStage::Effects;
    let extra = u64::from(
        matches!(source.source, GpuVisualFrameSource::Solid(_)) && source.spatial_plan.is_none(),
    ) + u64::from(
        !source.effect_plan.is_identity()
            && source.effect_plan.processing_domain() == EffectColorDomain::SceneLinearRgb,
    );
    estimate
        .effects
        .checked_add(repeated_texture_demand(width, height, extra, stage)?, stage)?;
    estimate.total = retained;
    estimate.total.checked_add(
        estimate.source_materialization,
        GpuVisualFrameActiveWorkingSetStage::SourceMaterialization,
    )?;
    estimate.total.checked_add(estimate.effects, stage)?;
    Ok(estimate)
}

/// Estimate one complete visual node plus GPU frames retained by earlier
/// child nodes in the same prepared closure.
pub fn estimate_gpu_visual_frame_active_working_set(
    request: &GpuVisualFrameRequest<'_>,
    retained_closure: GpuVisualFrameActiveTextureDemand,
) -> Result<GpuVisualFrameActiveWorkingSetEstimate, GpuVisualFrameActiveWorkingSetEstimateError> {
    if request.width == 0 || request.height == 0 {
        return Err(GpuVisualFrameActiveWorkingSetEstimateError::EmptyCanvas);
    }
    let mut estimate = GpuVisualFrameActiveWorkingSetEstimate {
        retained_closure,
        ..GpuVisualFrameActiveWorkingSetEstimate::default()
    };
    let mut external_adjustments = 0_u64;
    let mut inline_mix_adjustments = 0_u64;

    for element in request.elements {
        match element {
            GpuVisualFrameElement::Source(source) => {
                estimate_visual_source(request, source, &mut estimate)?;
            }
            GpuVisualFrameElement::Adjustment { effect_plan, opacity, blend_policy, .. } => {
                if (effect_plan.is_identity()
                    && *blend_policy == mondrian_effects::EffectPassBlendPolicy::Mix)
                    || opacity.clamp(0.0, 1.0) == 0.0
                {
                    continue;
                }
                if effect_plan.processing_domain() == EffectColorDomain::SceneLinearRgb
                    && *blend_policy == mondrian_effects::EffectPassBlendPolicy::Mix
                {
                    inline_mix_adjustments = inline_mix_adjustments.checked_add(1).ok_or(
                        GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow {
                            stage: GpuVisualFrameActiveWorkingSetStage::WorkingComposite,
                        },
                    )?;
                }
                if effect_plan.processing_domain() != EffectColorDomain::SceneLinearRgb {
                    external_adjustments = external_adjustments.checked_add(1).ok_or(
                        GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow {
                            stage: GpuVisualFrameActiveWorkingSetStage::Effects,
                        },
                    )?;
                    estimate.effects.checked_add(
                        repeated_texture_demand(
                            request.width,
                            request.height,
                            3,
                            GpuVisualFrameActiveWorkingSetStage::Effects,
                        )?,
                        GpuVisualFrameActiveWorkingSetStage::Effects,
                    )?;
                }
            }
            GpuVisualFrameElement::CrossDissolve { left, right, .. } => {
                for input in [left, right] {
                    if let GpuVisualTransitionInput::Source(source) = input {
                        estimate_visual_source(request, source, &mut estimate)?;
                    }
                }
                // Each endpoint owns a conservative two-texture accumulator,
                // including the explicit transparent case, then one additional
                // working texture carries the dissolve result.
                estimate.transitions.checked_add(
                    repeated_texture_demand(
                        request.width,
                        request.height,
                        5,
                        GpuVisualFrameActiveWorkingSetStage::Transitions,
                    )?,
                    GpuVisualFrameActiveWorkingSetStage::Transitions,
                )?;
            }
        }
    }

    let composite_textures = external_adjustments
        .checked_mul(3)
        .and_then(|extra| extra.checked_add(2))
        .and_then(|textures| textures.checked_add(inline_mix_adjustments))
        .ok_or(
            GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow {
                stage: GpuVisualFrameActiveWorkingSetStage::WorkingComposite,
            },
        )?;
    estimate.working_composite = repeated_texture_demand(
        request.width,
        request.height,
        composite_textures,
        GpuVisualFrameActiveWorkingSetStage::WorkingComposite,
    )?;

    let mut total = GpuVisualFrameActiveTextureDemand::default();
    for (demand, stage) in [
        (
            estimate.retained_closure,
            GpuVisualFrameActiveWorkingSetStage::RetainedClosure,
        ),
        (
            estimate.source_materialization,
            GpuVisualFrameActiveWorkingSetStage::SourceMaterialization,
        ),
        (
            estimate.effects,
            GpuVisualFrameActiveWorkingSetStage::Effects,
        ),
        (
            estimate.transitions,
            GpuVisualFrameActiveWorkingSetStage::Transitions,
        ),
        (
            estimate.working_composite,
            GpuVisualFrameActiveWorkingSetStage::WorkingComposite,
        ),
    ] {
        total.checked_add(demand, stage)?;
    }
    estimate.total = total;
    Ok(estimate)
}

fn estimate_visual_source(
    request: &GpuVisualFrameRequest<'_>,
    source: &GpuVisualSourceLayer,
    estimate: &mut GpuVisualFrameActiveWorkingSetEstimate,
) -> Result<(), GpuVisualFrameActiveWorkingSetEstimateError> {
    let (width, height) = source.source.extent(request.width, request.height);
    if let Some(spatial) = &source.spatial_plan {
        if !source.effect_plan.is_identity() {
            return Err(GpuVisualFrameActiveWorkingSetEstimateError::ConflictingSourceEffects);
        }
        let stage = GpuVisualFrameActiveWorkingSetStage::Effects;
        estimate
            .effects
            .checked_add(estimate_visual_spatial_plan(spatial, width, height)?, stage)?;
    }
    let upload_textures = match source.source {
        GpuVisualFrameSource::ColorManaged { .. } | GpuVisualFrameSource::Native { .. } => 2,
        GpuVisualFrameSource::CompactYuv { .. } => 1,
        GpuVisualFrameSource::Working(_) | GpuVisualFrameSource::DataTexture(_) => 1,
        GpuVisualFrameSource::Solid(_) if source.spatial_plan.is_some() => 1,
        GpuVisualFrameSource::GpuWorking(_) | GpuVisualFrameSource::Solid(_) => 0,
    };
    if upload_textures > 0 {
        estimate.source_materialization.checked_add(
            repeated_texture_demand(
                width,
                height,
                upload_textures,
                GpuVisualFrameActiveWorkingSetStage::SourceMaterialization,
            )?,
            GpuVisualFrameActiveWorkingSetStage::SourceMaterialization,
        )?;
    }
    if let GpuVisualFrameSource::CompactYuv { frame, .. } = &source.source {
        let (bytes, textures) = crate::cpu_yuv::queue_plane_demand(frame).map_err(|_| {
            GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow {
                stage: GpuVisualFrameActiveWorkingSetStage::SourceMaterialization,
            }
        })?;
        estimate.source_materialization.checked_add(
            GpuVisualFrameActiveTextureDemand { bytes, textures },
            GpuVisualFrameActiveWorkingSetStage::SourceMaterialization,
        )?;
    }
    if !source.effect_plan.is_identity()
        && source.effect_plan.processing_domain() != EffectColorDomain::SceneLinearRgb
    {
        // A conservative two-texture source-local accumulator plus
        // working→processing, processing Effect, and processing→working outputs.
        estimate.effects.checked_add(
            repeated_texture_demand(
                width,
                height,
                5,
                GpuVisualFrameActiveWorkingSetStage::Effects,
            )?,
            GpuVisualFrameActiveWorkingSetStage::Effects,
        )?;
    }
    Ok(())
}

pub(crate) fn estimate_visual_spatial_plan(
    spatial: &GpuVisualSpatialPlan,
    width: u32,
    height: u32,
) -> Result<GpuVisualFrameActiveTextureDemand, GpuVisualFrameActiveWorkingSetEstimateError> {
    estimate_segment_spatial_plan(spatial, width, height, None)
}

/// Destinations already charged to one ordered compositor segment, by grid.
#[derive(Default)]
pub(crate) struct SegmentSpatialOutputs(
    std::collections::HashMap<mondrian_effects::EffectFrameExtent, u64>,
);

pub(crate) fn estimate_segment_spatial_plan(
    spatial: &GpuVisualSpatialPlan,
    width: u32,
    height: u32,
    segment: Option<&mut SegmentSpatialOutputs>,
) -> Result<GpuVisualFrameActiveTextureDemand, GpuVisualFrameActiveWorkingSetEstimateError> {
    if spatial.pipeline.processing_domain() != EffectColorDomain::SceneLinearRgb {
        return Err(GpuVisualFrameActiveWorkingSetEstimateError::UnsupportedSpatialDomain);
    }
    let slots = spatial.auxiliary.iter().map(|input| input.slot).collect::<Vec<_>>();
    let plan = crate::spatial_driver::gpu_spatial_chain_plan_with_auxiliary(
        &spatial.pipeline,
        width,
        height,
        &slots,
    )
    .map_err(
        |_| GpuVisualFrameActiveWorkingSetEstimateError::InvalidSpatialChain { width, height },
    )?;
    let stage = GpuVisualFrameActiveWorkingSetStage::Effects;
    let textures = plan
        .scratch_texture_demand()
        .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow { stage })?;
    let mut demand = GpuVisualFrameActiveTextureDemand { bytes: plan.scratch_bytes, textures };
    let outputs = if let Some(segment) = segment
        && let Some(extent) = plan.alternating_output_extent()
    {
        let resident = segment.0.entry(extent).or_default();
        let required = plan.stage_outputs.textures.min(2);
        let additional = required.saturating_sub(*resident);
        *resident = (*resident).max(required);
        repeated_texture_demand(extent.width(), extent.height(), additional, stage)?
    } else {
        plan.stage_outputs
    };
    demand.checked_add(outputs, stage)?;
    let mut uploads = std::collections::HashSet::new();
    let mut transparent = std::collections::HashSet::new();
    for input in &spatial.auxiliary {
        let (width, height) = match &input.picture {
            GpuVisualAuxiliaryPicture::Cpu(frame) => {
                if !uploads.insert(frame.rgba_f32() as *const _) {
                    continue;
                }
                let descriptor = frame.descriptor();
                (descriptor.width, descriptor.height)
            }
            GpuVisualAuxiliaryPicture::Transparent { width, height } => {
                if !transparent.insert((*width, *height)) {
                    continue;
                }
                (*width, *height)
            }
            GpuVisualAuxiliaryPicture::Gpu(_) => continue,
        };
        demand.checked_add(repeated_texture_demand(width, height, 1, stage)?, stage)?;
    }
    Ok(demand)
}

fn repeated_texture_demand(
    width: u32,
    height: u32,
    textures: u64,
    stage: GpuVisualFrameActiveWorkingSetStage,
) -> Result<GpuVisualFrameActiveTextureDemand, GpuVisualFrameActiveWorkingSetEstimateError> {
    let one = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(u64::from(product_gpu_working_bytes_per_pixel())))
        .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow { stage })?;
    let bytes = one
        .checked_mul(textures)
        .ok_or(GpuVisualFrameActiveWorkingSetEstimateError::ArithmeticOverflow { stage })?;
    Ok(GpuVisualFrameActiveTextureDemand { bytes, textures })
}

const IDENTITY_AFFINE: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

enum PreparedElement {
    Source(PreparedSourceLayer),
    Adjustment {
        effect_plan: Arc<CompiledEffectGpuPlan>,
        opacity: f32,
        blend_policy: mondrian_effects::EffectPassBlendPolicy,
        frame_seed: i64,
    },
}

impl PreparedElement {
    fn as_composite_layer(&self) -> GpuCompositeLayer<'_> {
        match self {
            Self::Source(source) => source.as_composite_layer(),
            Self::Adjustment { effect_plan, opacity, blend_policy, frame_seed } => {
                GpuCompositeLayer {
                    source: GpuCompositeLayerSource::Adjustment,
                    opacity: *opacity,
                    blend_policy: *blend_policy,
                    transform: IDENTITY_AFFINE,
                    effect_plan: Some(effect_plan),
                    frame_seed: *frame_seed,
                }
            }
        }
    }
}

struct PreparedSourceLayer {
    source: GpuVisualFrameSource,
    opacity: f32,
    blend_mode: BlendMode,
    transform: [f32; 6],
    effect_plan: Option<Arc<CompiledEffectGpuPlan>>,
    spatial_plan: Option<Arc<CompiledEffectGpuPipeline>>,
    auxiliary: Vec<PreparedAuxiliaryInput>,
    frame_seed: i64,
}

pub(crate) struct PreparedAuxiliaryInput {
    slot: u32,
    frame: GpuColorFrameHandle,
    sampling: mondrian_core::ImageSampling,
    policy: AuxiliaryPolicy,
    transform: [f32; 6],
}

impl PreparedSourceLayer {
    fn auxiliary_bindings(&self) -> Vec<GpuSpatialAuxiliaryRaster<'_>> {
        visual_auxiliary_bindings(&self.auxiliary)
    }
    fn as_composite_layer(&self) -> GpuCompositeLayer<'_> {
        GpuCompositeLayer {
            source: match &self.source {
                GpuVisualFrameSource::ColorManaged { .. }
                | GpuVisualFrameSource::CompactYuv { .. }
                | GpuVisualFrameSource::Native { .. } => {
                    unreachable!("encoded source must cross GPU input color before compositing")
                }
                GpuVisualFrameSource::Working(frame) => GpuCompositeLayerSource::CpuFrame(frame),
                GpuVisualFrameSource::DataTexture(frame) => {
                    GpuCompositeLayerSource::CpuDataTexture(frame)
                }
                GpuVisualFrameSource::GpuWorking(frame) => GpuCompositeLayerSource::GpuFrame(frame),
                GpuVisualFrameSource::Solid(color) => GpuCompositeLayerSource::SolidColor(*color),
            },
            opacity: self.opacity,
            blend_policy: mondrian_effects::EffectPassBlendPolicy::Blend(self.blend_mode),
            transform: self.transform,
            effect_plan: self.effect_plan.as_deref(),
            frame_seed: self.frame_seed,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_visual_auxiliary_inputs(
    plan: Option<&GpuVisualSpatialPlan>,
    working_color_space: WorkingColorSpace,
    compositor: &GpuFrameCompositor,
    runtime: &mut RenderGpuOutputBoundaryRuntime,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
    diagnostics: &mut RenderColorStageDiagnostics,
) -> Result<Vec<PreparedAuxiliaryInput>, GpuVisualFrameExecutionError> {
    let Some(plan) = plan else {
        return Ok(Vec::new());
    };
    let mut uploads = std::collections::HashMap::<_, GpuColorFrameHandle>::new();
    let mut transparent = std::collections::HashMap::<_, GpuColorFrameHandle>::new();
    plan.auxiliary
        .iter()
        .map(|input| {
            let frame = match &input.picture {
                GpuVisualAuxiliaryPicture::Gpu(frame) => frame.clone(),
                GpuVisualAuxiliaryPicture::Cpu(frame) => {
                    let key = frame.rgba_f32() as *const _;
                    if let Some(existing) = uploads.get(&key) {
                        existing.clone()
                    } else {
                        let record = runtime
                            .upload_wgpu_working_frame(device, queue, frame)
                            .map_err(|error| {
                                GpuVisualFrameExecutionError::AuxiliaryUpload(Box::new(error))
                            })?;
                        diagnostics.accumulate(record.stage_diagnostics);
                        uploads.insert(key, record.output.clone());
                        record.output
                    }
                }
                GpuVisualAuxiliaryPicture::Transparent { width, height } => {
                    let key = (*width, *height);
                    if let Some(existing) = transparent.get(&key) {
                        existing.clone()
                    } else {
                        let output = runtime
                            .record_wgpu_solid_source(
                                compositor,
                                device,
                                queue,
                                encoder,
                                *width,
                                *height,
                                working_color_space,
                                Color::TRANSPARENT,
                            )?
                            .output;
                        transparent.insert(key, output.clone());
                        output
                    }
                }
            };
            Ok(PreparedAuxiliaryInput {
                slot: input.slot,
                frame,
                sampling: input.sampling,
                policy: input.policy,
                transform: input.transform,
            })
        })
        .collect()
}

pub(crate) fn visual_auxiliary_bindings(
    auxiliary: &[PreparedAuxiliaryInput],
) -> Vec<GpuSpatialAuxiliaryRaster<'_>> {
    auxiliary
        .iter()
        .map(|input| GpuSpatialAuxiliaryRaster {
            slot: input.slot,
            frame: &input.frame,
            sampling: input.sampling,
            transform: input.transform,
            policy: input.policy,
        })
        .collect()
}

#[cfg(test)]
mod spatial_grant_tests {
    use super::*;
    use mondrian_effects::{
        compile_reference_render_graph, lower_effect_graph_to_gpu_pipeline,
        EffectGraphBuilderState, EffectRenderOp, ShadowHighlightGrade,
    };

    #[test]
    fn mixed_spatial_grant_tracks_actual_stage_rasters_and_private_storage() {
        use mondrian_effects::{DetailPreservingUpscaleGrade, InvertChannels, UpscaleAlpha};
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::Invert {
            channels: InvertChannels::RedGreenAlpha,
            blend_with_original: 0.25,
        });
        graph.append_unary(EffectRenderOp::DetailPreservingUpscale {
            grade: DetailPreservingUpscaleGrade::new(200., 0., 50., UpscaleAlpha::Bicubic).unwrap(),
        });
        graph.append_unary(EffectRenderOp::GaussianBlur { radius: 3. });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let plan = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 320, 180).unwrap();
        assert_eq!(plan.stage_outputs.textures, 3);
        let spatial = GpuVisualSpatialPlan {
            pipeline: Arc::new(pipeline),
            auxiliary: Vec::new(),
        };
        let demand = estimate_visual_spatial_plan(&spatial, 320, 180).unwrap();
        // The first output is still 320×180. The two remaining outputs
        // and the private blur ping-pong plane are at 640×360.
        assert_eq!(demand.textures, 4);
        assert_eq!(
            demand.bytes,
            16 * (320 * 180 + 2 * 640 * 360) + plan.scratch_bytes
        );
        assert_exact_grant(demand);
    }

    #[test]
    fn shadow_highlight_grant_covers_the_output_and_private_window() {
        let mut graph = EffectGraphBuilderState::new();
        graph.append_unary(EffectRenderOp::ShadowHighlight {
            grade: ShadowHighlightGrade::default(),
        });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let spatial = GpuVisualSpatialPlan {
            pipeline: Arc::new(lower_effect_graph_to_gpu_pipeline(&graph).unwrap()),
            auxiliary: vec![],
        };
        let effects = estimate_visual_spatial_plan(&spatial, 640, 360).unwrap();
        assert_eq!(effects.textures, 2);
        assert_eq!(effects.bytes, 640 * 360 * 32 + 20_960);
        assert_exact_grant(effects);
    }

    #[test]
    fn mixed_private_resources_exhaust_both_grants_at_the_admitted_limit() {
        use mondrian_effects::{IntegratedColorGrade, IntegratedColorParameters, PrismBlurGrade};
        let mut graph = EffectGraphBuilderState::new();
        let grade = IntegratedColorGrade::new(
            IntegratedColorParameters {
                hsl_set_color: [0.8, 0.25, 0.1, 1.],
                hsl_blur: 12.,
                hsl_show_mask: true,
                ..Default::default()
            },
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        graph.append_unary(EffectRenderOp::IntegratedColor { grade });
        graph.append_unary(EffectRenderOp::PrismBlur { grade: PrismBlurGrade::default() });
        let graph = compile_reference_render_graph(graph.finish()).unwrap();
        let spatial = GpuVisualSpatialPlan {
            pipeline: Arc::new(lower_effect_graph_to_gpu_pipeline(&graph).unwrap()),
            auxiliary: Vec::new(),
        };
        let demand = estimate_visual_spatial_plan(&spatial, 1280, 720).unwrap();
        // Two stage outputs, one grading image and two masks, one optical intermediate.
        assert_eq!(demand.textures, 6);
        assert_exact_grant(demand);
    }

    fn assert_exact_grant(effects: GpuVisualFrameActiveTextureDemand) {
        // Input materialization is admitted by its own stage. Isolate the
        // amount this stage adds to the enclosing visual frame.
        let estimate = GpuVisualFrameActiveWorkingSetEstimate {
            effects,
            total: effects,
            ..Default::default()
        };
        let admit = |bytes, textures| {
            GpuVisualFrameExecutionResourceGrant::new(bytes, textures).admit(estimate)
        };
        assert!(admit(effects.bytes, effects.textures).is_ok());
        for (bytes, textures) in [
            (effects.bytes - 1, effects.textures),
            (effects.bytes, effects.textures - 1),
        ] {
            assert_eq!(
                admit(bytes, textures),
                Err(
                    GpuVisualFrameActiveWorkingSetAdmissionError::GrantExceeded {
                        required_bytes: effects.bytes,
                        required_textures: effects.textures,
                        granted_bytes: bytes,
                        granted_textures: textures,
                    }
                )
            );
        }
    }
}
