//! Renderer-owned Viewer GPU execution contracts.
//!
//! These payloads contain only render, media, and effect facts. Playback
//! tickets, cache identities, Window registration, and headless completion are
//! Adapter metadata and deliberately remain outside this Interface.

use std::sync::Arc;

use mondrian_core::{types::BlendMode, ColorMatrixCoefficients, ColorSpace};
use mondrian_effects::{CompiledEffectGpuPlan, PreparedHeterogeneousCpuCompletion};
use mondrian_media::{
    CpuYuvFrame, DecodedFrameResidency, DecodedGpuFrameHandleKind, DecodedVideoChromaLocation,
    DecodedVideoMatrix, DecodedVideoRange, DecodedVideoSampling, DecodedVideoSurfaceFormat,
    PreviewNativeDecodedFrame,
};

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use crate::execute_native_decoded_frame_import;
#[cfg(target_os = "windows")]
use crate::D3D12NativeVideoImportBackend;
#[cfg(target_os = "macos")]
use crate::MetalNativeVideoImportBackend;
#[cfg(target_os = "linux")]
use crate::VulkanNativeVideoImportBackend;
use crate::{
    CpuColorFrame, CpuSourceColorFrame, GpuColorFrameIdAllocator, GpuColorFrameResource,
    GpuColorFrameWgpuResource, GpuColorFrameWgpuResourcePool, GpuNativeDecodedFrameImportContract,
    GpuNativeDecodedFrameImportError, GpuNativeDecodedFrameImportPlan,
    GpuNativeDecodedFrameImportSupport, GpuNativeDecodedFrameTextureFormat,
    GpuNativeDecodedFrameVideoSampling, GpuNativeYuvDecoder, GpuVideoChromaLocation, GpuVideoRange,
    GpuVisualSpatialPlan, HeterogeneousGpuContinuationRequest,
    NativeVideoImportCandidateTimingReceipt, NativeVideoImportCandidateToken,
    NativeVideoImportCpuTimings, NativeVideoImportGpuTimingDiagnostics,
    NativeVideoImportGpuTimingPolicy, NativeVideoImportGpuTimingSample, RenderInputTransform,
    TimelineSolidColorLayer,
};

/// One exact CPU-prefix completion consumed by a Viewer GPU continuation.
///
/// The layer points at this frame-local table by address. Separating the
/// move-only completion from the reusable Viewer layer plan keeps render
/// topology immutable while ensuring the CPU value can be consumed exactly
/// once during command recording.
pub struct ViewerHeterogeneousGpuInput {
    /// Exact graph/generation/frame/resource binding expected by the renderer.
    pub request: HeterogeneousGpuContinuationRequest,
    /// Private CPU-prefix pixels and pending GPU suffix token chain.
    pub completion: PreparedHeterogeneousCpuCompletion,
}

/// One renderer-neutral source branch entering Viewer GPU execution.
///
/// Ordinary Timeline layers and two-input visual Transitions share this exact
/// source contract so media/color/effect preparation cannot diverge.
pub enum ViewerGpuSourceLayer {
    /// Working-space media with preferred GPU inputs and a CPU correctness fallback.
    Media {
        /// CPU working frame used if GPU input preparation cannot execute.
        frame: Option<CpuColorFrame>,
        /// Whether `frame` is a normalized non-color DataTexture payload that
        /// must enter the compositor through the typed numeric bypass.
        is_data_texture: bool,
        /// Encoded CPU source for a GPU input color transform.
        gpu_source: Option<ViewerGpuMediaSource>,
        /// Native decoder surface for low-copy renderer import.
        native_source: Option<ViewerGpuNativeSource>,
        /// Compact CPU YUV planes for direct GPU video materialization.
        cpu_yuv_source: Option<ViewerGpuCpuYuvSource>,
        /// Address into
        /// [`crate::ViewerGpuExecutionRequest::heterogeneous_inputs`] when this
        /// source begins at an already-completed CPU Effect prefix.
        ///
        /// A heterogeneous source is exclusive with the ordinary CPU/GPU/native
        /// source fields and requires an identity `effect_plan`: the exact GPU
        /// suffix is already carried by the addressed completion.
        heterogeneous_input: Option<u32>,
        /// Layer opacity.
        opacity: f32,
        /// Canonical Timeline blend mode.
        blend_mode: BlendMode,
        /// Timeline affine transform.
        transform: [f32; 6],
        /// Working-space GPU effect plan.
        effect_plan: Arc<CompiledEffectGpuPlan>,
        /// Admitted whole-graph spatial chain for this layer, when the caller
        /// chose the GPU over the CPU fallback.
        ///
        /// Exclusive with a non-identity `effect_plan`: the driver records the
        /// whole chain, including any point stages it lowered, so the compositor
        /// rejects a layer that carries both.
        spatial_plan: Option<GpuVisualSpatialPlan>,
        /// Timeline seed for temporal effects.
        frame_seed: i64,
    },
    /// Frozen temporal effects recorded into the Viewer-owned command stream.
    Temporal(Box<ViewerGpuTemporalLayer>),
    /// Full-frame solid color.
    SolidColor {
        /// Solid layer contract.
        layer: TimelineSolidColorLayer,
        /// Working-space GPU effect plan.
        effect_plan: Arc<CompiledEffectGpuPlan>,
        /// Source-local spatial chain with an identity point plan.
        spatial_plan: Option<GpuVisualSpatialPlan>,
    },
}

/// Placement of one prepared temporal picture in the working composite.
pub struct ViewerGpuTemporalLayer {
    /// Exact source frames and ordered device passes.
    pub picture: Arc<crate::temporal_gpu::ViewerTemporalPicture>,
    /// Layer opacity.
    pub opacity: f32,
    /// Canonical Timeline blend mode.
    pub blend_mode: BlendMode,
    /// Timeline affine transform.
    pub transform: [f32; 6],
    /// Seed used by compositing blend modes.
    pub frame_seed: i64,
}

/// One input to a typed two-input Viewer visual Transition.
pub enum ViewerGpuTransitionInput {
    /// Explicit absence of coverage from a disabled endpoint.
    Transparent,
    /// Media or generated source prepared through the ordinary source seam.
    Source(Box<ViewerGpuSourceLayer>),
}

/// Complete payload for one typed two-input Viewer visual Transition.
///
/// Execution layers box this payload once so ordinary source and adjustment
/// nodes do not inherit the combined inline size of both Transition endpoints.
pub struct ViewerGpuCrossDissolveLayer {
    /// Earlier edit endpoint.
    pub left: ViewerGpuTransitionInput,
    /// Later edit endpoint.
    pub right: ViewerGpuTransitionInput,
    /// Normalized interpolation coefficient.
    pub progress: f32,
}

/// One renderer-neutral layer or graph node entering Viewer GPU execution.
pub enum ViewerGpuExecutionLayer {
    /// Ordinary source occupying one position in the bottom-to-top stack.
    Source(Box<ViewerGpuSourceLayer>),
    /// Full-frame adjustment over the current working composite.
    Adjustment {
        /// Working-space GPU effect plan.
        effect_plan: Arc<CompiledEffectGpuPlan>,
        /// Adjustment opacity.
        opacity: f32,
        /// Adjustment pass policy.
        blend_policy: mondrian_effects::EffectPassBlendPolicy,
        /// Timeline seed for temporal effects.
        frame_seed: i64,
    },
    /// Two independently prepared sources replacing their endpoint Clips at
    /// one Track-stack position.
    CrossDissolve(Box<ViewerGpuCrossDissolveLayer>),
}

/// Select the CPU working compositor when typed source alpha exceeds the
/// Viewer GPU compositor's exact input contract. The result can still be
/// carried by the ordinary GPU presentation route. GPU recording remains
/// responsible for validating the materialized descriptors.
pub fn viewer_gpu_alpha_composite_blocker(
    layers: &[ViewerGpuExecutionLayer],
    width: u32,
    height: u32,
) -> Option<crate::GpuCompositingBlockerReason> {
    let mut active_layers = layers.iter().filter(|layer| match layer {
        ViewerGpuExecutionLayer::Source(source) => source.has_contribution(),
        ViewerGpuExecutionLayer::Adjustment { opacity, effect_plan, blend_policy, .. } => {
            *opacity > 0.0
                && !(*blend_policy == mondrian_effects::EffectPassBlendPolicy::Mix
                    && effect_plan.is_identity())
        }
        ViewerGpuExecutionLayer::CrossDissolve(transition) => {
            transition.active_sources().any(ViewerGpuSourceLayer::has_contribution)
        }
    });
    let first = active_layers.next()?;
    let second = active_layers.next();
    if second.is_none()
        && let ViewerGpuExecutionLayer::Source(source) = first
        && source.can_preserve_associated_raster(width, height)
    {
        return None;
    }

    std::iter::once(first)
        .chain(second)
        .chain(active_layers)
        .any(|layer| match layer {
            ViewerGpuExecutionLayer::Source(source) => source.needs_exact_alpha_composition(),
            ViewerGpuExecutionLayer::Adjustment { .. } => false,
            ViewerGpuExecutionLayer::CrossDissolve(transition) => transition
                .active_sources()
                .any(|source| source.has_contribution() && source.needs_exact_alpha_composition()),
        })
        .then_some(crate::GpuCompositingBlockerReason::AlphaRequiresCpu)
}

impl ViewerGpuCrossDissolveLayer {
    fn active_sources(&self) -> impl Iterator<Item = &ViewerGpuSourceLayer> {
        [
            (&self.left, self.progress < 1.0),
            (&self.right, self.progress > 0.0),
        ]
        .into_iter()
        .filter_map(|(endpoint, active)| match endpoint {
            ViewerGpuTransitionInput::Source(source) if active => Some(source.as_ref()),
            _ => None,
        })
    }
}

impl ViewerGpuSourceLayer {
    pub(crate) fn known_image_descriptors(&self) -> [Option<crate::ColorFrameDescriptor>; 2] {
        match self {
            Self::Media { frame, gpu_source, is_data_texture: false, .. } => [
                frame.as_ref().map(CpuColorFrame::descriptor),
                gpu_source.as_ref().map(|source| source.source.descriptor()),
            ],
            _ => [None; 2],
        }
    }

    fn has_contribution(&self) -> bool {
        match self {
            Self::Media { opacity, .. } => *opacity > 0.0,
            Self::SolidColor { layer, .. } => layer.opacity > 0.0 && layer.color.a > 0.0,
            Self::Temporal(layer) => layer.opacity > 0.0,
        }
    }

    fn needs_exact_alpha_composition(&self) -> bool {
        self.known_image_descriptors()
            .into_iter()
            .flatten()
            .any(|d| !d.alpha.is_coverage() || !d.alpha.is_straight_compatible())
    }

    fn can_preserve_associated_raster(&self, width: u32, height: u32) -> bool {
        let Self::Media {
            opacity,
            blend_mode,
            transform,
            effect_plan,
            spatial_plan: None,
            ..
        } = self
        else {
            return false;
        };
        crate::gpu_compositor::preserves_single_layer_geometry(
            *opacity,
            mondrian_effects::EffectPassBlendPolicy::Blend(*blend_mode),
            *transform,
            Some(effect_plan),
        ) && self.known_image_descriptors().into_iter().flatten().all(|d| {
            (d.alpha.is_coverage() && d.alpha.is_straight_compatible())
                || (d.alpha.is_premultiplied() && d.width == width && d.height == height)
        })
    }
}

/// CPU media source plus its exact GPU input transform contract.
#[derive(Debug, Clone)]
pub struct ViewerGpuMediaSource {
    /// CPU-decoded RGBA8 or scene-linear float source.
    pub source: Arc<CpuSourceColorFrame>,
    /// Source/import to timeline-working-space transform.
    pub input_transform: RenderInputTransform,
    /// Residency reported by the decoder boundary.
    pub decoder_residency: DecodedFrameResidency,
    /// Native decoder handle family, when one was produced.
    pub decoder_handle_kind: Option<DecodedGpuFrameHandleKind>,
    /// Decoder output surface before CPU RGBA conversion.
    pub decoded_surface_format: DecodedVideoSurfaceFormat,
    /// Decoder-reported video sampling facts.
    pub decoded_video_sampling: DecodedVideoSampling,
}

/// Native decoder source plus its complete source-to-working transform.
#[derive(Debug, Clone)]
pub struct ViewerGpuNativeSource {
    /// Resolved source color space represented by the native surface.
    pub source_color_space: ColorSpace,
    /// Complete source-to-working input transform.
    pub input_transform: RenderInputTransform,
    /// Width materialized into the renderer working graph.
    pub materialization_width: u32,
    /// Height materialized into the renderer working graph.
    pub materialization_height: u32,
    /// Media-owned native frame payload consumed by renderer import.
    pub native_frame: Arc<PreviewNativeDecodedFrame>,
}

/// Compact CPU YUV source plus its complete GPU materialization contract.
#[derive(Debug, Clone)]
pub struct ViewerGpuCpuYuvSource {
    /// Media-owned compact luma and interleaved chroma planes.
    pub frame: Arc<CpuYuvFrame>,
    /// Complete source-to-working input transform.
    pub input_transform: RenderInputTransform,
    /// Width materialized into the renderer working graph.
    pub materialization_width: u32,
    /// Height materialized into the renderer working graph.
    pub materialization_height: u32,
}

/// Exact source/working device-object contract; no decoded surface or frame identity.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NativeVideoInputBackendPreparation {
    pub(crate) input: crate::ColorFrameDescriptor,
    pub(crate) output: crate::ColorFrameDescriptor,
    pub(crate) transform: RenderInputTransform,
}

/// Move-only loan of the original native input cache and its physical shader layout.
pub(crate) struct NativeVideoInputBackendCache {
    pub(crate) runtime: crate::RenderGpuOutputBoundaryRuntime,
    pub(crate) source: (&'static str, wgpu::BindGroupLayout),
}

impl NativeVideoInputBackendCache {
    pub(crate) fn prepare(
        &mut self,
        plans: &[NativeVideoInputBackendPreparation],
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(), crate::color_stage::RenderGpuFusedInputError> {
        for plan in plans {
            self.runtime.prepare_fused_yuv_descriptor_backend(
                &plan.transform,
                plan.input,
                plan.output,
                (self.source.0, &self.source.1),
                device,
                queue,
            )?;
        }
        Ok(())
    }
}

/// Renderer backend lifetime for native decoded-frame import.
pub struct NativeVideoImportRuntime {
    support: GpuNativeDecodedFrameImportSupport,
    pub(crate) cpu_yuv_decoder: GpuNativeYuvDecoder,
    #[cfg(target_os = "windows")]
    backend: Option<D3D12NativeVideoImportBackend>,
    #[cfg(target_os = "macos")]
    backend: Option<MetalNativeVideoImportBackend>,
    #[cfg(target_os = "linux")]
    backend: Option<VulkanNativeVideoImportBackend>,
}

impl NativeVideoImportRuntime {
    /// Create the backend implementation selected for one renderer device.
    pub fn new(adapter: &wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self::new_with_gpu_timing_policy(
            adapter,
            device,
            queue,
            NativeVideoImportGpuTimingPolicy::default(),
        )
    }

    /// Create the backend with an explicit native-import timing policy.
    pub fn new_with_gpu_timing_policy(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        gpu_timing_policy: NativeVideoImportGpuTimingPolicy,
    ) -> Self {
        Self::new_with_resource_pool_and_gpu_timing_policy(
            adapter,
            device,
            queue,
            Arc::new(GpuColorFrameWgpuResourcePool::default()),
            gpu_timing_policy,
        )
    }

    /// Create a backend that shares a device-scoped color-frame resource pool.
    pub fn new_with_resource_pool(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        resource_pool: Arc<GpuColorFrameWgpuResourcePool>,
    ) -> Self {
        Self::new_with_resource_pool_and_gpu_timing_policy(
            adapter,
            device,
            queue,
            resource_pool,
            NativeVideoImportGpuTimingPolicy::default(),
        )
    }

    /// Create a shared-resource backend with an explicit timing policy.
    pub fn new_with_resource_pool_and_gpu_timing_policy(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        resource_pool: Arc<GpuColorFrameWgpuResourcePool>,
        gpu_timing_policy: NativeVideoImportGpuTimingPolicy,
    ) -> Self {
        #[cfg(target_os = "windows")]
        {
            match D3D12NativeVideoImportBackend::new_with_resource_pool_and_gpu_timing_policy(
                adapter,
                device,
                queue,
                resource_pool,
                gpu_timing_policy,
            ) {
                Ok(backend) => Self {
                    support: backend.support().clone(),
                    cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
                    backend: Some(backend),
                },
                Err(error) => Self {
                    support: GpuNativeDecodedFrameImportSupport::unavailable_with_reason(
                        format!("{:?}", adapter.get_info().backend),
                        format!("native D3D12VA YUV + OCIO backend unavailable: {error}"),
                    ),
                    cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
                    backend: None,
                },
            }
        }
        #[cfg(target_os = "macos")]
        {
            match MetalNativeVideoImportBackend::new_with_resource_pool(
                adapter,
                device,
                queue,
                resource_pool,
                gpu_timing_policy,
            ) {
                Ok(backend) => Self {
                    support: backend.support().clone(),
                    cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
                    backend: Some(backend),
                },
                Err(error) => Self {
                    support: GpuNativeDecodedFrameImportSupport::unavailable_with_reason(
                        format!("{:?}", adapter.get_info().backend),
                        format!("native VideoToolbox Metal + OCIO backend unavailable: {error}"),
                    ),
                    cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
                    backend: None,
                },
            }
        }
        #[cfg(target_os = "linux")]
        {
            let _ = gpu_timing_policy;
            match VulkanNativeVideoImportBackend::new_with_resource_pool(
                adapter,
                device,
                queue,
                resource_pool,
            ) {
                Ok(backend) => Self {
                    support: backend.support().clone(),
                    cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
                    backend: Some(backend),
                },
                Err(error) => Self {
                    support: GpuNativeDecodedFrameImportSupport::unavailable_with_reason(
                        format!("{:?}", adapter.get_info().backend),
                        format!("native Vulkan video import + OCIO backend unavailable: {error}"),
                    ),
                    cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
                    backend: None,
                },
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = (device, queue, resource_pool, gpu_timing_policy);
            Self {
                support: unavailable_native_import_support(adapter, device.features()),
                cpu_yuv_decoder: GpuNativeYuvDecoder::new(device),
            }
        }
    }

    /// Return immutable native import capabilities and blocker evidence.
    pub fn support(&self) -> GpuNativeDecodedFrameImportSupport {
        self.support.clone()
    }

    /// Exact renderer-qualified decoder device root for this device generation.
    ///
    /// Only the Windows same-device D3D12VA Adapter requires explicit
    /// installation into the Media worker family. Other platform Adapters
    /// import external decoder storage without sharing their renderer device.
    pub fn decoder_device_root(&self) -> Option<mondrian_media::RendererHwAccelDeviceContext> {
        #[cfg(target_os = "windows")]
        if let Some(backend) = self.backend.as_ref() {
            return Some(backend.decoder_device_root());
        }
        None
    }

    /// Begin one explicit Viewer-candidate attribution scope.
    pub fn begin_viewer_candidate(&mut self) -> Option<NativeVideoImportCandidateToken> {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if let Some(backend) = self.backend.as_mut() {
            return backend.begin_viewer_candidate();
        }
        None
    }

    /// End the exact Viewer-candidate scope on success or failure.
    ///
    /// Active timing returns a move-only receipt only for a successful record.
    pub fn end_viewer_candidate(
        &mut self,
        candidate: Option<NativeVideoImportCandidateToken>,
        viewer_record_succeeded: bool,
    ) -> Option<NativeVideoImportCandidateTimingReceipt> {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if let Some(backend) = self.backend.as_mut() {
            return backend.end_viewer_candidate(candidate, viewer_record_succeeded);
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let _ = (candidate, viewer_record_succeeded);
        None
    }

    /// Return accumulated native-import CPU attribution for the current candidate.
    pub fn frame_cpu_timings(&self) -> NativeVideoImportCpuTimings {
        #[cfg(target_os = "windows")]
        if let Some(backend) = self.backend.as_ref() {
            return backend.frame_cpu_timings();
        }
        #[cfg(target_os = "macos")]
        if let Some(backend) = self.backend.as_ref() {
            return backend.frame_cpu_timings();
        }
        #[cfg(target_os = "linux")]
        if let Some(backend) = self.backend.as_ref() {
            return backend.frame_cpu_timings();
        }
        NativeVideoImportCpuTimings::default()
    }

    /// Collect callbacks after the execution owner has polled the device.
    pub fn collect_gpu_timings_after_device_poll(&mut self) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if let Some(backend) = self.backend.as_mut() {
            backend.collect_gpu_timings_after_device_poll();
        }
    }

    /// Drain completed native-import hardware timestamp samples.
    pub fn take_completed_gpu_timings(&mut self) -> Vec<NativeVideoImportGpuTimingSample> {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if let Some(backend) = self.backend.as_mut() {
            return backend.take_completed_gpu_timings();
        }
        Vec::new()
    }

    /// Cumulative native-import GPU timing coverage and availability.
    pub fn gpu_timing_diagnostics(&self) -> NativeVideoImportGpuTimingDiagnostics {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if let Some(backend) = self.backend.as_ref() {
            return backend.gpu_timing_diagnostics();
        }
        #[cfg(target_os = "linux")]
        if self.support.renderer_backend_ready {
            return NativeVideoImportGpuTimingDiagnostics::inactive(
                false,
                "native-import GPU timestamp attribution is not implemented for this backend",
            );
        }
        NativeVideoImportGpuTimingDiagnostics::inactive(
            false,
            self.support
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "native video import backend is unavailable".to_owned()),
        )
    }

    /// Bounded native-import contract and compatibility bridge residency.
    pub fn pool_residency(&self) -> (usize, usize) {
        #[cfg(target_os = "windows")]
        if let Some(backend) = self.backend.as_ref() {
            return (backend.contract_pool_count(), backend.bridge_entry_count());
        }
        (0, 0)
    }

    /// Decoder surfaces retained until their final renderer read completes.
    pub fn retained_source_count(&self) -> usize {
        #[cfg(target_os = "windows")]
        if let Some(backend) = self.backend.as_ref() {
            return backend.retained_source_count();
        }
        #[cfg(target_os = "macos")]
        if let Some(backend) = self.backend.as_ref() {
            return backend.retained_source_count();
        }
        #[cfg(target_os = "linux")]
        if let Some(backend) = self.backend.as_ref() {
            return backend.retained_source_count();
        }
        0
    }

    /// Close native release admission and non-blockingly join its release worker.
    ///
    /// Standalone callers must keep driving GPU completion and retain this runtime
    /// until this returns `true` and `retained_source_count()` is zero. Further
    /// native imports are forbidden after retirement starts. Viewer execution
    /// invokes this through its existing consuming retirement owner.
    pub fn poll_native_release_retirement(
        &mut self,
    ) -> Result<bool, GpuNativeDecodedFrameImportError> {
        #[cfg(target_os = "linux")]
        if let Some(backend) = self.backend.as_mut() {
            return backend.poll_retirement();
        }
        Ok(true)
    }

    /// Non-blockingly retire native decoder sources after renderer completion.
    pub fn retire_completed_source_residency(
        &mut self,
    ) -> Result<usize, GpuNativeDecodedFrameImportError> {
        #[cfg(target_os = "windows")]
        if let Some(backend) = self.backend.as_mut() {
            return backend.retire_completed_source_residency();
        }
        Ok(0)
    }

    /// Wait for native owners already released by completed GPU work without
    /// closing this runtime to subsequent decoded-frame admission.
    pub fn wait_for_released_source_residency_until(
        &mut self,
        _deadline: std::time::Instant,
    ) -> Result<usize, GpuNativeDecodedFrameImportError> {
        #[cfg(target_os = "linux")]
        if let Some(backend) = self.backend.as_mut() {
            return backend.wait_for_released_sources_until(_deadline);
        }
        self.retire_completed_source_residency()
    }

    pub(crate) fn input_backend_preparation(
        &self,
        source: &ViewerGpuNativeSource,
    ) -> Result<NativeVideoInputBackendPreparation, GpuNativeDecodedFrameImportError> {
        let contract = native_decoded_frame_import_contract(
            source.source_color_space,
            &source.input_transform,
            source.materialization_width,
            source.materialization_height,
            &source.native_frame,
        )?;
        let (input, output) = contract.validated_frame_descriptors(&self.support)?;
        Ok(NativeVideoInputBackendPreparation {
            input,
            output,
            transform: contract.input_transform,
        })
    }

    pub(crate) fn input_backends_are_prepared(
        &self,
        plans: &[NativeVideoInputBackendPreparation],
    ) -> bool {
        if plans.is_empty() {
            return true;
        }
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if let Some(backend) = &self.backend {
            return backend.input_backends_are_prepared(plans);
        }
        false
    }

    pub(crate) fn take_input_backend_cache(&mut self) -> Option<NativeVideoInputBackendCache> {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if let Some(backend) = &mut self.backend {
            return backend.take_input_backend_cache();
        }
        None
    }

    pub(crate) fn return_input_backend_cache(&mut self, cache: NativeVideoInputBackendCache) {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if let Some(backend) = &mut self.backend {
            backend.return_input_backend_cache(cache);
            return;
        }
        unreachable!("a loaned input cache retains its device backend");
    }

    /// Prepare contract-specific native input color objects without adopting
    /// the decoder surface, allocating frame textures, or submitting GPU work.
    pub fn prepare_import_backend_objects(
        &mut self,
        source_color_space: ColorSpace,
        input_transform: &RenderInputTransform,
        output_width: u32,
        output_height: u32,
        native_frame: &PreviewNativeDecodedFrame,
    ) -> Result<(), GpuNativeDecodedFrameImportError> {
        let contract = native_decoded_frame_import_contract(
            source_color_space,
            input_transform,
            output_width,
            output_height,
            native_frame,
        )?;
        let mut ids = GpuColorFrameIdAllocator::new(1).map_err(|error| {
            GpuNativeDecodedFrameImportError::BackendRejected {
                reason: format!("native import preparation id allocation failed: {error}"),
            }
        })?;
        let plan =
            GpuNativeDecodedFrameImportPlan::from_contract(&mut ids, contract, &self.support)?;
        #[cfg(target_os = "windows")]
        {
            self.backend
                .as_mut()
                .ok_or_else(|| GpuNativeDecodedFrameImportError::BackendRejected {
                    reason: self
                        .support
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
                })?
                .prepare_import_plan(&plan)
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            self.backend
                .as_mut()
                .ok_or_else(|| GpuNativeDecodedFrameImportError::BackendRejected {
                    reason: self
                        .support
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
                })?
                .prepare_import_plan(&plan)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = plan;
            Err(GpuNativeDecodedFrameImportError::BackendRejected {
                reason: self
                    .support
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
            })
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn check_source_reuse(
        &mut self,
        frames: &[&PreviewNativeDecodedFrame],
    ) -> Result<(), GpuNativeDecodedFrameImportError> {
        if let Some(backend) = self.backend.as_mut() {
            backend.check_source_reuse(frames)?;
        }
        Ok(())
    }
    /// Import one native decoder payload into a renderer-owned working resource.
    pub fn import(
        &mut self,
        ids: &mut GpuColorFrameIdAllocator,
        source_color_space: ColorSpace,
        input_transform: &RenderInputTransform,
        output_width: u32,
        output_height: u32,
        native_frame: &PreviewNativeDecodedFrame,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, GpuNativeDecodedFrameImportError>
    {
        let contract = native_decoded_frame_import_contract(
            source_color_space,
            input_transform,
            output_width,
            output_height,
            native_frame,
        )?;
        #[cfg(target_os = "windows")]
        {
            let backend = self.backend.as_mut().ok_or_else(|| {
                GpuNativeDecodedFrameImportError::BackendRejected {
                    reason: self
                        .support
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
                }
            })?;
            execute_native_decoded_frame_import(backend, ids, contract, native_frame)
                .map(|execution| execution.resource)
        }
        #[cfg(target_os = "macos")]
        {
            let backend = self.backend.as_mut().ok_or_else(|| {
                GpuNativeDecodedFrameImportError::BackendRejected {
                    reason: self
                        .support
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
                }
            })?;
            execute_native_decoded_frame_import(backend, ids, contract, native_frame)
                .map(|execution| execution.resource)
        }
        #[cfg(target_os = "linux")]
        {
            let backend = self.backend.as_mut().ok_or_else(|| {
                GpuNativeDecodedFrameImportError::BackendRejected {
                    reason: self
                        .support
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
                }
            })?;
            execute_native_decoded_frame_import(backend, ids, contract, native_frame)
                .map(|execution| execution.resource)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = (ids, contract, native_frame);
            Err(GpuNativeDecodedFrameImportError::BackendRejected {
                reason: self
                    .support
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| "native video backend is unavailable".to_owned()),
            })
        }
    }
}

fn native_decoded_frame_import_contract(
    source_color_space: ColorSpace,
    input_transform: &RenderInputTransform,
    output_width: u32,
    output_height: u32,
    native_frame: &PreviewNativeDecodedFrame,
) -> Result<GpuNativeDecodedFrameImportContract, GpuNativeDecodedFrameImportError> {
    let source_texture_format = native_source_texture_format_from_decoded(
        native_frame.surface_format,
    )
    .ok_or_else(|| GpuNativeDecodedFrameImportError::BackendRejected {
        reason: format!(
            "decoded native surface format {:?} has no renderer import contract",
            native_frame.surface_format
        ),
    })?;
    let video_sampling = native_video_sampling_from_decoded(
        source_color_space,
        source_texture_format,
        native_frame.diagnostics.decoded_video_sampling,
    )
    .ok_or_else(|| GpuNativeDecodedFrameImportError::BackendRejected {
        reason: "decoded native surface has incomplete video sampling metadata".to_owned(),
    })?;
    Ok(GpuNativeDecodedFrameImportContract {
        width: native_frame.width,
        height: native_frame.height,
        output_width,
        output_height,
        source_color_space,
        input_transform: input_transform.clone(),
        handle_kind: native_frame.handle_kind(),
        source_texture_format,
        video_sampling,
        label: format!("native-working-{}", native_frame.handle.id().get()),
    })
}

/// Map a media decoded-surface fact into the renderer import format.
pub fn native_source_texture_format_from_decoded(
    format: DecodedVideoSurfaceFormat,
) -> Option<GpuNativeDecodedFrameTextureFormat> {
    GpuNativeDecodedFrameTextureFormat::try_from(format).ok()
}

/// Resolve decoder sampling facts into a fail-closed renderer contract.
pub fn native_video_sampling_from_decoded(
    source_color_space: ColorSpace,
    source_texture_format: GpuNativeDecodedFrameTextureFormat,
    decoded: DecodedVideoSampling,
) -> Option<GpuNativeDecodedFrameVideoSampling> {
    decoded_video_sampling_for_surface(
        source_color_space,
        source_texture_format.physical_descriptor()?,
        decoded,
    )
}

pub(crate) fn decoded_video_sampling_for_surface(
    source_color_space: ColorSpace,
    physical: mondrian_media::DecodedVideoSurfaceDescriptor,
    decoded: DecodedVideoSampling,
) -> Option<GpuNativeDecodedFrameVideoSampling> {
    let range = match decoded.range {
        DecodedVideoRange::Limited => GpuVideoRange::Limited,
        DecodedVideoRange::Full => GpuVideoRange::Full,
        DecodedVideoRange::Unknown => return None,
    };
    if decoded.bit_depth != physical.component_bit_depth {
        return None;
    }
    let (matrix, chroma_location) = match physical.color_model {
        mondrian_media::DecodedVideoSurfaceColorModel::Ycbcr => {
            let matrix = match decoded.matrix {
                DecodedVideoMatrix::Unknown
                | DecodedVideoMatrix::Unsupported
                | DecodedVideoMatrix::Rgb => return None,
                DecodedVideoMatrix::Bt709 => ColorMatrixCoefficients::Bt709,
                DecodedVideoMatrix::Bt2020NonConstant => ColorMatrixCoefficients::Bt2020NonConstant,
                DecodedVideoMatrix::Fcc => ColorMatrixCoefficients::Fcc,
                DecodedVideoMatrix::Bt470Bg => ColorMatrixCoefficients::Bt470Bg,
                DecodedVideoMatrix::Smpte170M => ColorMatrixCoefficients::Smpte170M,
                DecodedVideoMatrix::Smpte240M => ColorMatrixCoefficients::Smpte240M,
            };
            (
                matrix,
                if physical.chroma_subsampling
                    == Some(mondrian_media::DecodedVideoSurfaceChromaSubsampling::Cs444)
                {
                    GpuVideoChromaLocation::Unspecified
                } else {
                    decoded_chroma_location_to_gpu(decoded.chroma_location)?
                },
            )
        }
        mondrian_media::DecodedVideoSurfaceColorModel::Rgb => {
            if source_color_space.encoding().matrix != ColorMatrixCoefficients::Rgb {
                return None;
            }
            (
                ColorMatrixCoefficients::Rgb,
                GpuVideoChromaLocation::Unspecified,
            )
        }
    };
    Some(GpuNativeDecodedFrameVideoSampling {
        range,
        matrix,
        transfer: source_color_space.encoding().transfer,
        bit_depth: decoded.bit_depth,
        chroma_location,
    })
}

fn decoded_chroma_location_to_gpu(
    location: DecodedVideoChromaLocation,
) -> Option<GpuVideoChromaLocation> {
    match location {
        DecodedVideoChromaLocation::Left => Some(GpuVideoChromaLocation::Left),
        DecodedVideoChromaLocation::Center => Some(GpuVideoChromaLocation::Center),
        DecodedVideoChromaLocation::TopLeft => Some(GpuVideoChromaLocation::TopLeft),
        DecodedVideoChromaLocation::Unknown
        | DecodedVideoChromaLocation::Top
        | DecodedVideoChromaLocation::BottomLeft
        | DecodedVideoChromaLocation::Bottom => None,
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn unavailable_native_import_support(
    adapter: &wgpu::Adapter,
    device_features: wgpu::Features,
) -> GpuNativeDecodedFrameImportSupport {
    let info = adapter.get_info();
    let reason = match info.backend {
        wgpu::Backend::Dx12
            if !device_features.intersects(
                wgpu::Features::TEXTURE_FORMAT_NV12 | wgpu::Features::TEXTURE_FORMAT_P010,
            ) =>
        {
            "wgpu Dx12 device has no enabled native video texture format".to_owned()
        }
        wgpu::Backend::Dx12 => {
            "wgpu Dx12 native video backend was not constructed on this platform".to_owned()
        }
        wgpu::Backend::Vulkan => {
            "wgpu Vulkan renderer has no external-memory native video import path".to_owned()
        }
        wgpu::Backend::Metal => {
            "wgpu Metal renderer has no CVPixelBuffer/IOSurface native video import path".to_owned()
        }
        wgpu::Backend::Gl => "wgpu GL renderer has no native video import path".to_owned(),
        wgpu::Backend::BrowserWebGpu => {
            "browser WebGPU cannot import desktop native decoder surfaces".to_owned()
        }
        wgpu::Backend::Noop => "noop renderer cannot import native decoder surfaces".to_owned(),
    };
    GpuNativeDecodedFrameImportSupport::unavailable_with_reason(
        format!("{:?}", info.backend),
        reason,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associated_alpha_requires_cpu_only_when_the_gpu_must_change_samples() {
        use mondrian_core::{
            ColorFrameAlpha, ImageSampling, WorkingColorSpace, WorkingRgbaF32Frame,
        };
        let graph = mondrian_effects::compile_reference_render_graph(
            mondrian_effects::EffectGraphBuilderState::new().finish(),
        )
        .unwrap();
        let plan = Arc::new(mondrian_effects::lower_effect_graph_to_gpu_plan(&graph).unwrap());
        let media = |alpha, opacity| ViewerGpuSourceLayer::Media {
            frame: Some(CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: ImageSampling::UNIT_SQUARE,
                width: 2,
                height: 1,
                color_space: WorkingColorSpace::LinearRec709,
                alpha,
                data: vec![[0.25, -0.05, 0.0, 0.0]; 2],
            })),
            is_data_texture: false,
            gpu_source: None,
            native_source: None,
            cpu_yuv_source: None,
            heterogeneous_input: None,
            opacity,
            blend_mode: BlendMode::Normal,
            transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            effect_plan: Arc::clone(&plan),
            spatial_plan: None,
            frame_seed: 0,
        };
        let layer =
            |alpha, opacity| ViewerGpuExecutionLayer::Source(Box::new(media(alpha, opacity)));
        let associated = ColorFrameAlpha::PremultipliedFloat;
        let coverage = ColorFrameAlpha::StraightCoverage;
        let needs_cpu = Some(crate::GpuCompositingBlockerReason::AlphaRequiresCpu);
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(&[layer(associated, 1.0)], 2, 1),
            None
        );
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(&[layer(associated, 1.0)], 3, 1),
            needs_cpu
        );
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(&[layer(associated, 0.5)], 2, 1),
            needs_cpu
        );
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(
                &[layer(coverage, 1.0), layer(associated, 1.0)],
                2,
                1
            ),
            needs_cpu,
        );
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(
                &[layer(coverage, 0.0), layer(associated, 1.0)],
                2,
                1
            ),
            None,
        );
        // Even a single full-frame source stops being a pass-through when
        // its identity point placeholder accompanies an actual spatial chain.
        let mut builder = mondrian_effects::EffectGraphBuilderState::new();
        builder.append_unary(mondrian_effects::EffectRenderOp::Twirl {
            grade: mondrian_effects::TwirlGrade::new(180.0, 50.0, [1.0, 0.5]).unwrap(),
        });
        let graph = mondrian_effects::compile_reference_render_graph(builder.finish()).unwrap();
        let pipeline =
            Arc::new(mondrian_effects::lower_effect_graph_to_gpu_pipeline(&graph).unwrap());
        for (alpha, expected) in [(associated, needs_cpu), (coverage, None)] {
            let mut source = media(alpha, 1.0);
            let ViewerGpuSourceLayer::Media { spatial_plan, .. } = &mut source else {
                unreachable!();
            };
            *spatial_plan = Some(GpuVisualSpatialPlan {
                pipeline: Arc::clone(&pipeline),
                auxiliary: Vec::new(),
            });
            let spatial = ViewerGpuExecutionLayer::Source(Box::new(source));
            assert_eq!(
                viewer_gpu_alpha_composite_blocker(&[spatial], 2, 1),
                expected
            );
        }
        let dissolve = |progress| {
            ViewerGpuExecutionLayer::CrossDissolve(Box::new(ViewerGpuCrossDissolveLayer {
                left: ViewerGpuTransitionInput::Source(Box::new(media(coverage, 1.0))),
                right: ViewerGpuTransitionInput::Source(Box::new(media(associated, 1.0))),
                progress,
            }))
        };
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(&[dissolve(0.0)], 2, 1),
            None
        );
        assert_eq!(
            viewer_gpu_alpha_composite_blocker(&[dissolve(0.5)], 2, 1),
            needs_cpu
        );
    }

    #[test]
    fn decoded_surface_mapping_is_explicit_and_fail_closed() {
        assert_eq!(
            native_source_texture_format_from_decoded(DecodedVideoSurfaceFormat::Nv12),
            Some(GpuNativeDecodedFrameTextureFormat::Nv12)
        );
        assert_eq!(
            native_source_texture_format_from_decoded(DecodedVideoSurfaceFormat::P010),
            Some(GpuNativeDecodedFrameTextureFormat::P010)
        );
        assert_eq!(
            native_source_texture_format_from_decoded(DecodedVideoSurfaceFormat::Unknown),
            None
        );
    }

    #[test]
    fn full_resolution_chroma_does_not_require_a_subsample_origin() {
        let decoded = DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Bt709,
            range: DecodedVideoRange::Limited,
            chroma_location: DecodedVideoChromaLocation::Unknown,
            bit_depth: 10,
        };
        let physical =
            DecodedVideoSurfaceFormat::Yuv444p10le.descriptor().expect("planar descriptor");
        let sampling = decoded_video_sampling_for_surface(ColorSpace::Rec709, physical, decoded)
            .expect("co-sited full-resolution chroma");
        assert_eq!(
            sampling.chroma_location,
            GpuVideoChromaLocation::Unspecified
        );
        assert!(decoded_video_sampling_for_surface(
            ColorSpace::Rec709,
            physical,
            DecodedVideoSampling { range: DecodedVideoRange::Unknown, ..decoded }
        )
        .is_none());
        assert!(decoded_video_sampling_for_surface(
            ColorSpace::Rec709,
            physical,
            DecodedVideoSampling { matrix: DecodedVideoMatrix::Unknown, ..decoded }
        )
        .is_none());
        assert!(decoded_video_sampling_for_surface(
            ColorSpace::Rec709,
            DecodedVideoSurfaceFormat::Yuv422p10le.descriptor().expect("422 descriptor"),
            decoded
        )
        .is_none());
    }

    #[test]
    fn p010_sampling_requires_proven_ten_bit_yuv_facts() {
        let valid = native_video_sampling_from_decoded(
            ColorSpace::Rec2100Pq,
            GpuNativeDecodedFrameTextureFormat::P010,
            DecodedVideoSampling {
                matrix: DecodedVideoMatrix::Bt2020NonConstant,
                range: DecodedVideoRange::Limited,
                chroma_location: DecodedVideoChromaLocation::Left,
                bit_depth: 10,
            },
        )
        .expect("valid P010 sampling");
        assert_eq!(valid.range, GpuVideoRange::Limited);
        assert_eq!(valid.bit_depth, 10);

        assert!(native_video_sampling_from_decoded(
            ColorSpace::Rec2100Pq,
            GpuNativeDecodedFrameTextureFormat::P010,
            DecodedVideoSampling {
                matrix: DecodedVideoMatrix::Bt2020NonConstant,
                range: DecodedVideoRange::Unknown,
                chroma_location: DecodedVideoChromaLocation::Left,
                bit_depth: 10,
            },
        )
        .is_none());
        assert!(native_video_sampling_from_decoded(
            ColorSpace::Rec2100Pq,
            GpuNativeDecodedFrameTextureFormat::P010,
            DecodedVideoSampling {
                matrix: DecodedVideoMatrix::Bt2020NonConstant,
                range: DecodedVideoRange::Limited,
                chroma_location: DecodedVideoChromaLocation::Left,
                bit_depth: 8,
            },
        )
        .is_none());
    }

    #[test]
    fn native_sampling_preserves_explicit_bt601_and_rejects_unsupported_matrix() {
        let decoded = DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Smpte170M,
            range: DecodedVideoRange::Limited,
            chroma_location: DecodedVideoChromaLocation::Left,
            bit_depth: 8,
        };
        let sampling = native_video_sampling_from_decoded(
            ColorSpace::Rec601Ntsc,
            GpuNativeDecodedFrameTextureFormat::Nv12,
            decoded,
        )
        .expect("BT.601 matrix can enter the native GPU conversion path");
        assert_eq!(sampling.matrix, ColorMatrixCoefficients::Smpte170M);
        assert_eq!(
            sampling.transfer,
            mondrian_core::ColorTransferCharacteristic::Smpte170M
        );

        assert!(native_video_sampling_from_decoded(
            ColorSpace::Rec2100Pq,
            GpuNativeDecodedFrameTextureFormat::P010,
            DecodedVideoSampling {
                matrix: DecodedVideoMatrix::Unsupported,
                range: DecodedVideoRange::Limited,
                chroma_location: DecodedVideoChromaLocation::Left,
                bit_depth: 10,
            },
        )
        .is_none());

        for matrix in [DecodedVideoMatrix::Unknown, DecodedVideoMatrix::Rgb] {
            assert!(
                native_video_sampling_from_decoded(
                    ColorSpace::Rec2100Pq,
                    GpuNativeDecodedFrameTextureFormat::P010,
                    DecodedVideoSampling {
                        matrix,
                        range: DecodedVideoRange::Limited,
                        chroma_location: DecodedVideoChromaLocation::Left,
                        bit_depth: 10,
                    },
                )
                .is_none(),
                "YUV sampling must not infer or accept matrix {matrix:?}"
            );
        }
    }
}
