//! # mondrian-renderer
//!
//! GPU 渲染引擎（基于 wgpu）。
//!
//! 提供：
//! - `GpuContext`：wgpu Device/Queue/Adapter 管理
//! - `PreparedVisualProgram`：不可变视觉作者状态编译
//! - `GpuFrameCompositor`：类型化工作域合成
//! - `ViewerGpuExecutionRuntime`：有界 Viewer GPU 执行

mod advanced_lightning_gpu;
mod bilateral_gpu;
mod camera_lens_blur_gpu;
pub mod clean_plate;
pub mod color;
pub mod color_accuracy;
pub mod color_frame;
pub mod color_reference;
pub mod color_report_vocab;
mod color_stage;
pub mod color_transform;
pub mod context;
mod cpu_visual_execution;
pub use cpu_visual_execution::TimelineCpuVisualExecutionLease;
mod ambient_occlusion_gpu;
mod auto_correct_gpu;
mod card_field_gpu;
mod caustics_gpu;
pub mod clip_motion;
mod cpu_yuv;
mod creative_lut_gpu;
pub mod cross_application_qualification;
mod data_plane_gpu;
mod dead_pixel_fixer_gpu;
mod detail_preserving_upscale_gpu;
pub mod display_calibration;
mod display_matte;
mod drop_shadow_gpu;
mod dual_texture_pass;
pub mod effect_sampling;
mod equalize_gpu;
mod face_detection_gpu;
mod field_depth_gpu;
mod film_damage_gpu;
mod foam_gpu;
mod fog3d_gpu;
mod glass_gpu;
mod histogram_gpu;
mod light_rays_gpu;
mod mapped_surface_gpu;
mod mask_deformation_gpu;
mod mask_path_stroke_gpu;
mod media_analysis;
mod mosaic_gpu;
mod motion_warp_gpu;
mod multi_source_gpu;
pub mod native_plane;
mod paint_gpu;
mod particle_system_gpu;
pub mod point_tracking;
mod point_trails_gpu;
mod shadow_highlight_gpu;
mod shatter_gpu;
pub mod spatial_driver;
mod spatial_pass_gpu;
pub mod stabilization;
mod stabilization_gpu;
mod storage_remap;
mod video_collage_gpu;
mod wave_world_gpu;
pub use display_matte::GpuDisplayCalibrationBackdrop;
pub use spatial_driver::{
    choose_spatial_chain, choose_spatial_chain_for_plan, gpu_spatial_chain_plan,
    GpuSpatialChainBlocker, GpuSpatialChainPlan, GpuSpatialScratchPool,
    GpuSpatialScratchPoolDiagnostics, GpuSpatialStagePlan, SpatialChainChoice,
    SpatialChainChoiceDiagnostics, SpatialChainChoiceReason, SpatialChainPreference,
};
mod deflicker_gpu;
mod dense_flow_gpu;
#[cfg(target_os = "windows")]
pub mod dx12_shared_frame;
#[cfg(target_os = "windows")]
pub mod dx12_shared_output;
pub mod gpu_command;
pub mod gpu_completion_wake;
pub mod gpu_composite_execution;
pub mod gpu_compositor;
pub mod gpu_memory_capacity;
pub mod gpu_output_working_set;
pub mod gpu_qualification;
pub mod gpu_visual_frame;
mod heterogeneous_cpu;
pub mod heterogeneous_gpu;
#[cfg(target_os = "macos")]
pub mod metal_shared_frame;
mod motion_gpu;
pub mod native_video;
mod ocio_effect_gpu;
pub mod ocio_gpu;
pub mod picture_sampling;
pub mod prepared_visual_execution;
pub mod prepared_visual_frame_closure;
pub mod prepared_visual_program;
pub mod prepared_visual_range_closure;
pub mod profile;
pub mod program_scopes_gpu;
#[doc(hidden)]
pub mod qualification_attestation;
pub mod realtime_performance;
pub mod reference_output;
mod resident_encode;
mod resolved_visual_identity;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod shared_frame_validation;
pub mod shot_match;
pub mod signal_monitor;
pub mod source_frame_preparation;
pub mod temporal_gpu;
mod temporal_grain_gpu;
pub mod time_displacement_gpu;
pub mod time_displacement_host;
pub mod timeline_composite;
mod timeline_effect_routes;
pub mod timeline_render_plan;
pub mod timeline_temporal;
mod viewer_backend_preparation;
pub mod viewer_execution;
mod viewer_retirement;
pub mod viewer_runtime;
pub mod viewer_working_set;
#[cfg(feature = "validation")]
mod visual_execution_validation;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub mod vulkan_shared_frame;
pub mod working_float_policy;
pub use heterogeneous_cpu::{
    HeterogeneousCpuPrefixBatchCompletion, HeterogeneousCpuPrefixBatchError,
    HeterogeneousCpuPrefixBatchExecutor, HeterogeneousCpuPrefixBatchGrant,
    HeterogeneousCpuPrefixBatchItem, HeterogeneousCpuPrefixBatchOutput,
    HeterogeneousCpuPrefixBatchRequest, HeterogeneousCpuPrefixFrameContractViolation,
    HeterogeneousCpuPrefixSource, PreparedHeterogeneousEffectRoute,
};
pub mod viewer_spatial;

pub use gpu_memory_capacity::{query_gpu_device_memory_capacity, GpuDeviceMemoryCapacity};

pub use color_accuracy::{
    compare_code_values, compare_linear_rgba, compare_pq_hdr_display_rgba,
    compare_srgb_display_rgba8, CodeValueAccuracyBudget, CodeValueAccuracyError,
    CodeValueAccuracyReport, CodeValueAccuracyStatistics, LinearAccuracyBudget,
    LinearAccuracyChannelGroup, LinearAccuracyError, LinearAccuracyGroupReport,
    LinearAccuracyStatistics, LinearRgbaAccuracyBudget, LinearRgbaAccuracyReport,
    PqHdrDisplayAccuracyBudget, PqHdrDisplayAccuracyError, PqHdrDisplayAccuracyReport,
    PqHdrDisplayAccuracyStatistics, SrgbDisplayAccuracyBudget, SrgbDisplayAccuracyError,
    SrgbDisplayAccuracyReport, SrgbDisplayAccuracyStatistics,
};
pub use color_frame::{
    execute_native_decoded_frame_import, ColorFrameAlpha, ColorFrameDescriptor, ColorFrameDomain,
    ColorFrameEncoding, ColorFrameResidency, ColorFrameSpace, CpuColorFrame, CpuEncodedColorFrame,
    CpuEncodedFloatColorFrame, CpuEncodedUnorm16ColorFrame, CpuSourceColorFrame,
    EncodedRgbaF32Frame, GpuColorFrameAllocationPlan,
    GpuColorFrameBindGroupCacheKeyAllocationError, GpuColorFrameContract, GpuColorFrameHandle,
    GpuColorFrameHandleError, GpuColorFrameId, GpuColorFrameIdAllocationError,
    GpuColorFrameIdAllocator, GpuColorFrameReadback, GpuColorFrameReadbackError,
    GpuColorFrameReadbackPlan, GpuColorFrameResource, GpuColorFrameResourceTable,
    GpuColorFrameResourceTableError, GpuColorFrameTextureFormat, GpuColorFrameUploadError,
    GpuColorFrameUploadPlan, GpuColorFrameUploader, GpuColorFrameWgpuResource,
    GpuColorFrameWgpuResourcePool, GpuColorFrameWgpuResourcePoolDiagnostics,
    GpuColorFrameWgpuResourcePoolOptions, GpuNativeDecodedFrameImportBackend,
    GpuNativeDecodedFrameImportContract, GpuNativeDecodedFrameImportError,
    GpuNativeDecodedFrameImportExecution, GpuNativeDecodedFrameImportMode,
    GpuNativeDecodedFrameImportPlan, GpuNativeDecodedFrameImportPlanError,
    GpuNativeDecodedFrameImportRoute, GpuNativeDecodedFrameImportSource,
    GpuNativeDecodedFrameImportSupport, GpuNativeDecodedFrameImportSupportError,
    GpuNativeDecodedFrameSourceDescriptor, GpuNativeDecodedFrameSourceFormatError,
    GpuNativeDecodedFrameTextureFormat, GpuNativeDecodedFrameVideoSampling, GpuNativeRgbDecodePlan,
    GpuNativeRgbDecodePlanError, GpuResidentEncoderInputLease, GpuVideoChromaLocation,
    GpuVideoRange, LinearFloatSource, SourceAlphaInterpretationError,
    ViewerGpuPresentationOutputLease,
};
pub use color_reference::{
    import_external_color_reference, import_external_color_reference_with_limits,
    ColorReferenceDecoder, ColorReferenceDescriptor, ColorReferenceEncoding, ColorReferenceFrame,
    ColorReferenceImportLimits, ColorReferenceOrigin, ColorReferencePayloadFormat,
    ColorReferencePixels, ColorReferenceValidationError,
};
#[allow(unused_imports)]
pub(crate) use color_stage::{
    execute_cpu_input_stage, execute_cpu_input_stage_float,
    execute_cpu_input_stage_float_with_session, execute_cpu_input_stage_with_session,
    execute_cpu_output_boundary, execute_cpu_output_boundary_float,
    execute_cpu_output_boundary_float_with_session, execute_cpu_output_boundary_rgba8,
    execute_cpu_output_boundary_rgba8_with_session, execute_cpu_output_boundary_with_session,
    execute_cpu_output_stage, execute_cpu_output_stage_with_session,
    execute_cpu_program_monitor_boundary_rgba8,
    execute_cpu_program_monitor_boundary_rgba8_with_session,
    execute_cpu_program_monitor_presentation_rgba8,
    execute_cpu_program_monitor_presentation_rgba8_with_session,
    execute_cpu_program_monitor_presentation_rgba8_with_signal_monitoring_with_session,
    execute_cpu_source_input_stage, execute_cpu_source_input_stage_with_session,
    execute_cpu_working_transform, execute_cpu_working_transform_with_session,
    CpuRenderColorStageExecutor, CpuSignalMonitoringError, RenderColorStage,
    RenderColorStageDiagnostics, RenderColorStageExecution, RenderColorStageGpuBlockerBreakdown,
    RenderColorStageMode, RenderColorStagePlan, RenderColorStagePlanner,
    RenderGpuColorPassExecutionError, RenderGpuColorPassResolvedResources,
    RenderGpuColorPassSchedule, RenderGpuColorPassScheduleError, RenderGpuColorTransformRecord,
    RenderGpuColorTransformResourcePlan, RenderGpuColorTransformResourcePlanError,
    RenderGpuColorTransformRuntimeRecordError, RenderGpuCompositeGraphRecord,
    RenderGpuCompositeGraphRecordError, RenderGpuEffectDomainRecord,
    RenderGpuEffectDomainRecordError, RenderGpuInputStageRecord, RenderGpuInputStageResourcePlan,
    RenderGpuInputStageResourcePlanError, RenderGpuInputStageRuntimeRecordError,
    RenderGpuOutputBoundaryBackendContext, RenderGpuOutputBoundaryRecordError,
    RenderGpuOutputBoundaryRecordRequest, RenderGpuOutputBoundaryRuntime,
    RenderGpuOutputBoundaryRuntimeDiagnostics, RenderGpuOutputBoundaryRuntimeOwnedBackendContext,
    RenderGpuOutputBoundaryRuntimeRecordError, RenderGpuOutputDiagnosticArea,
    RenderGpuOutputFrameReport, RenderGpuOutputHealthAction, RenderGpuOutputHealthCheck,
    RenderGpuOutputHealthEvidence, RenderGpuOutputHealthReport, RenderGpuOutputHealthRootCause,
    RenderGpuOutputHealthSeverity, RenderGpuOutputHealthStatus, RenderGpuOutputHealthSummary,
    RenderGpuOutputHealthVerdict, RenderGpuOutputRuntimeDiagnosticsReport,
    RenderGpuOutputStageBackendContext, RenderGpuOutputStageDiagnosticsReport,
    RenderGpuOutputStageMaterializeError, RenderGpuOutputStageMaterializedResources,
    RenderGpuOutputStageReadbackError, RenderGpuOutputStageRecord, RenderGpuOutputStageRecordError,
    RenderGpuOutputStageRecordRequest, RenderGpuOutputStageResourcePlan,
    RenderGpuOutputStageResourcePlanError, RenderGpuWorkingFrameUploadError,
    RenderGpuWorkingFrameUploadRecord, RenderOutputColorBoundary,
    RenderOutputColorBoundaryExecutor, RenderOutputColorBoundaryFloat,
    RenderOutputColorBoundaryGpuRecordError, RenderOutputColorBoundaryPlanner,
    RenderOutputColorBoundaryRgba8, RenderOutputColorBoundaryStagePlan,
    RenderOutputColorBoundaryTarget, RenderProgramMonitorBoundaryRgba8,
    RenderProgramMonitorPresentationRgba8, RENDER_GPU_OUTPUT_HEALTH_REPORT_SCHEMA_VERSION,
};
pub use color_transform::{
    CpuColorTransformExecutor, RenderColorTransform, RenderColorTransformBackend,
    RenderColorTransformDiagnostics, RenderColorTransformDirection, RenderColorTransformError,
    RenderColorTransformExecutionFailure, RenderColorTransformGpuOptions,
    RenderColorTransformGpuPlan, RenderColorTransformGpuPlanner, RenderCpuColorExecutionSession,
    RenderEffectColorDomainGpuPlan, RenderEffectColorDomainGpuPlanError,
    RenderEffectColorDomainGpuPlanner, RenderInputTransform, RenderInputTransformResult,
    RenderIntermediateColorTransform, RenderMonitorAdaptation, RenderMonitorAdaptationError,
    RenderNamedColorTransform, RenderOcioDisplayView, RenderOutputTransformFloatResult,
    RenderOutputTransformResult,
};
pub use context::GpuContext;
pub use context::{
    native_video_texture_device_features, ocio_lut_filtering_device_features,
    program_scopes_device_features, request_adapter_with_native_video_preference,
};
pub use creative_lut_gpu::{
    GpuCreativeLutCacheConfig, GpuCreativeLutCacheDiagnostics, GpuCreativeLutError,
};
pub use cross_application_qualification::{
    CrossApplicationAccuracyBudget, CrossApplicationArtifactEvidence, CrossApplicationCaseReport,
    CrossApplicationComparisonStatistics, CrossApplicationFrameCoordinate,
    CrossApplicationMissingArtifact, CrossApplicationPairComparison,
    CrossApplicationPixelOrientation, CrossApplicationProducer,
    CrossApplicationProducerRequirement, CrossApplicationProducerScope,
    CrossApplicationQualificationArtifact, CrossApplicationQualificationCase,
    CrossApplicationQualificationError, CrossApplicationQualificationLimits,
    CrossApplicationQualificationProfile, CrossApplicationQualificationReport,
    CrossApplicationQualificationRun, CrossApplicationQualificationStatus,
    PreparedCrossApplicationQualification,
};
pub use display_calibration::{
    GpuDisplayCalibrationLut, GpuDisplayCalibrationPipeline, GpuDisplayCalibrationPipelineError,
    GpuDisplayCalibrationPlan, GpuDisplayCalibrationPlanError, GpuDisplayCalibrationPrepareError,
    GpuDisplayCalibrationPreparedPass, GpuDisplayCalibrationRecordError,
    GpuDisplayCalibrationRuntime, GpuDisplayCalibrationRuntimeDiagnostics,
    GpuDisplayCalibrationRuntimeError,
};
pub use gpu_composite_execution::{
    GpuCompositeExecutionDiagnostics, GpuCompositeExecutionPlan, GpuCompositeExecutionPlanError,
    GpuCompositeExecutionPlanner, GpuCompositeExecutionPolicy, GpuCompositeLayerExecution,
    GpuCompositeLayerFootprint, GpuCompositeRect, GpuCompositeSourceCrop,
    DEFAULT_GPU_COMPOSITE_TILE_DIMENSION, MAX_GPU_COMPOSITE_TILES,
};
pub use gpu_compositor::{
    evaluate_gpu_compositing_capability, GpuCompositeError, GpuCompositeLayer,
    GpuCompositeLayerSource, GpuCompositeRecord, GpuCompositeRequest, GpuCompositeSpatialLayer,
    GpuCompositeSpatialRequest, GpuCompositingBlockerReason, GpuCompositingCapability,
    GpuCompositingDiagnostics, GpuCompositorTextureBindingDiagnostics,
    GpuCompositorUniformArenaDiagnostics, GpuFrameCompositor, GpuPointEffectRecord,
    GpuSolidSourceRecord, GpuSpatialAuxiliaryRaster,
};
pub use gpu_output_working_set::{
    estimate_render_gpu_output_active_working_set, RenderGpuOutputActiveResourceDemand,
    RenderGpuOutputActiveWorkingSetAdmissionError, RenderGpuOutputActiveWorkingSetEstimate,
    RenderGpuOutputActiveWorkingSetEstimateError, RenderGpuOutputActiveWorkingSetStage,
    RenderGpuOutputExecutionResourceGrant,
};
pub use gpu_qualification::{
    GpuColorQualificationError, GpuColorQualificationExecutionPolicy,
    GpuColorQualificationPolicyError, GPU_COLOR_QUALIFICATION_POLICY_ENV,
    SEALED_GPU_COLOR_QUALIFICATION_POLICY,
};
pub use gpu_visual_frame::{
    estimate_gpu_visual_frame_active_working_set, GpuVisualAuxiliaryInput,
    GpuVisualAuxiliaryPicture, GpuVisualFrameActiveTextureDemand,
    GpuVisualFrameActiveWorkingSetAdmissionError, GpuVisualFrameActiveWorkingSetEstimate,
    GpuVisualFrameActiveWorkingSetEstimateError, GpuVisualFrameActiveWorkingSetStage,
    GpuVisualFrameElement, GpuVisualFrameExecutionError, GpuVisualFrameExecutionResourceGrant,
    GpuVisualFrameExecutor, GpuVisualFrameRecord, GpuVisualFrameRequest, GpuVisualFrameSource,
    GpuVisualSourceLayer, GpuVisualSpatialPlan, GpuVisualTransitionInput,
};
pub use heterogeneous_gpu::{
    record_heterogeneous_gpu_continuation, HeterogeneousGpuBatchId,
    HeterogeneousGpuCompletedContinuation, HeterogeneousGpuCompletedEvidence,
    HeterogeneousGpuCompletedFrame, HeterogeneousGpuContinuationBinding,
    HeterogeneousGpuContinuationError, HeterogeneousGpuContinuationRequest,
    HeterogeneousGpuContinuationRuntime, HeterogeneousGpuExecutionCapability,
    HeterogeneousGpuRecordResources, HeterogeneousGpuRecordedContinuation,
    HeterogeneousGpuRecordedEvidence, HeterogeneousGpuRecordingRequirements,
    HeterogeneousGpuResourceGrant, HeterogeneousGpuResourceKind,
    HeterogeneousGpuSubmissionAuthority, HeterogeneousGpuSubmittedContinuation,
    HeterogeneousGpuSubmittedEvidence,
};
pub use mondrian_core::{ResolvedVisualFrameIdentity, ResolvedVisualNodeMaterializationIdentity};
#[cfg(target_os = "windows")]
pub use native_video::{
    inspect_d3d12_native_decoded_frame, D3D12NativeDecodedFrameInspection,
    D3D12NativeDecodedFrameInspectionError, D3D12NativeVideoImportBackend,
    D3D12NativeVideoImportBackendCreateError, D3D12NativeVideoImportBackendOptions,
    NativeVideoAdapterError, NativeVideoAdapterLuid,
};
pub use native_video::{
    GpuNativeRgbDecodeRecordError, GpuNativeRgbDecoder, GpuNativeRgbPrepareError,
    GpuNativeRgbPreparedPass, GpuNativeVideoExtent, GpuNativeYuvDecodePlan,
    GpuNativeYuvDecodePlanError, GpuNativeYuvDecodeRecordError, GpuNativeYuvDecoder,
    GpuNativeYuvPlaneViews, GpuNativeYuvPreparedPass, GpuYuvChromaPlaneLayout,
    GpuYuvChromaSubsampling, GpuYuvCodeAlignment, NativeVideoImportCandidateTimingReceipt,
    NativeVideoImportCandidateToken, NativeVideoImportCpuTimings,
    NativeVideoImportGpuTimingDiagnostics, NativeVideoImportGpuTimingPolicy,
    NativeVideoImportGpuTimingSample, NativeVideoImportToken,
    GPU_NATIVE_IMPORT_MAX_STORAGE_PIXEL_RATIO, NATIVE_VIDEO_IMPORT_GPU_TIMING_MAX_CAPACITY,
    NATIVE_VIDEO_IMPORT_GPU_TIMING_SCHEMA_VERSION,
};
#[cfg(target_os = "macos")]
pub use native_video::{MetalNativeVideoImportBackend, MetalNativeVideoImportBackendCreateError};
#[cfg(target_os = "linux")]
pub use native_video::{VulkanNativeVideoImportBackend, VulkanNativeVideoImportBackendCreateError};
pub use ocio_gpu::{
    OcioGpuBindingContract, OcioGpuBindingContractValidationError,
    OcioGpuFullscreenWrapperContract, OcioGpuGeneratedProgramContract,
    OcioGpuGeneratedProgramDiagnostic, OcioGpuGeneratedProgramSourceKind,
    OcioGpuNagaShaderStageArtifact, OcioGpuShaderCache, OcioGpuShaderCacheDiagnostics,
    OcioGpuShaderDiagnostic, OcioGpuShaderError, OcioGpuShaderPlan, OcioGpuShaderRequest,
    OcioGpuShaderStage, OcioGpuShaderTargetLanguage, OcioGpuShaderTranslationCache,
    OcioGpuShaderTranslationCacheDiagnostics, OcioGpuShaderTranslationError,
    OcioGpuShaderTranslationFailure, OcioGpuShaderTranslationRequest, OcioGpuShaderTranslator,
    OcioGpuTexture2DBindingContract, OcioGpuTexture3DBindingContract, OcioGpuTranslatedShader,
    OcioGpuUniformBindingContract, OcioGpuWgpuBackendObjectError, OcioGpuWgpuBackendObjectRuntime,
    OcioGpuWgpuBackendObjectRuntimeDiagnostics, OcioGpuWgpuBackendPrepError,
    OcioGpuWgpuBackendPrepRuntime, OcioGpuWgpuBackendPrepRuntimeDiagnostics,
    OcioGpuWgpuBindGroupError, OcioGpuWgpuBindGroupLayoutDescriptorPlan,
    OcioGpuWgpuBindGroupLayoutEntryPlan, OcioGpuWgpuBindGroupPreparer, OcioGpuWgpuBindResource,
    OcioGpuWgpuBindResourceEntry, OcioGpuWgpuBindResourcePlan, OcioGpuWgpuBindResourcePlanError,
    OcioGpuWgpuBindingLayoutPlan, OcioGpuWgpuBindingLayoutPlanError, OcioGpuWgpuBindingPlan,
    OcioGpuWgpuBindingResource, OcioGpuWgpuBlocker, OcioGpuWgpuColorTargetFormat,
    OcioGpuWgpuExecutionPlan, OcioGpuWgpuFullscreenShaderContract, OcioGpuWgpuFullscreenTopology,
    OcioGpuWgpuLayoutBindingResource, OcioGpuWgpuLutTextureDimension, OcioGpuWgpuLutTextureExtent,
    OcioGpuWgpuLutTextureFormat, OcioGpuWgpuLutUploadError, OcioGpuWgpuLutUploadPlan,
    OcioGpuWgpuLutUploadResource, OcioGpuWgpuLutUploader, OcioGpuWgpuOcioBindGroup,
    OcioGpuWgpuPackedLutTexture, OcioGpuWgpuPackedLutUploadPlan, OcioGpuWgpuPackedUniformBuffer,
    OcioGpuWgpuPipelineBindGroupResource, OcioGpuWgpuPipelineBindGroupSlot,
    OcioGpuWgpuPipelineLayout, OcioGpuWgpuPipelineLayoutError, OcioGpuWgpuPipelineLayoutPlan,
    OcioGpuWgpuPipelineLayoutPreparer, OcioGpuWgpuPreparedBackendObjects,
    OcioGpuWgpuPreparedResources, OcioGpuWgpuPreparedStaticPipeline,
    OcioGpuWgpuPreparedWrapperInputLayout, OcioGpuWgpuRenderPassError,
    OcioGpuWgpuRenderPassNodePlan, OcioGpuWgpuRenderPipeline, OcioGpuWgpuRenderPipelineCache,
    OcioGpuWgpuRenderPipelineCacheDiagnostics, OcioGpuWgpuRenderPipelineDescriptorPlan,
    OcioGpuWgpuRenderPipelineError, OcioGpuWgpuResourceCache, OcioGpuWgpuResourceCacheDiagnostics,
    OcioGpuWgpuResourcePlan, OcioGpuWgpuSamplerBinding, OcioGpuWgpuSamplerBindingPolicy,
    OcioGpuWgpuSamplerFiltering, OcioGpuWgpuShaderModule, OcioGpuWgpuShaderModuleCache,
    OcioGpuWgpuShaderModuleCacheDiagnostics, OcioGpuWgpuShaderModuleError,
    OcioGpuWgpuShaderVisibility, OcioGpuWgpuStaticPipelineCacheDiagnostics,
    OcioGpuWgpuTexture2DUpload, OcioGpuWgpuTexture3DUpload, OcioGpuWgpuTextureContractMismatch,
    OcioGpuWgpuTextureSampleType, OcioGpuWgpuUniformUpload, OcioGpuWgpuUniformUploadError,
    OcioGpuWgpuUniformUploadPlan, OcioGpuWgpuUniformUploadResource, OcioGpuWgpuUniformUploader,
    OcioGpuWgpuUploadedLutTexture, OcioGpuWgpuUploadedLuts, OcioGpuWgpuUploadedTextureMismatch,
    OcioGpuWgpuUploadedUniformBuffer, OcioGpuWgpuUploadedUniformMismatch,
    OcioGpuWgpuWrapperBindingEntry, OcioGpuWgpuWrapperBindingPlan,
    OcioGpuWgpuWrapperBindingResource, OcioGpuWgpuWrapperInputBindingCacheDiagnostics,
    OcioGpuWgpuWrapperLinkBlocker, OcioGpuWgpuWrapperLinkPlan,
    OcioGpuWgpuWrapperShaderArtifactError, OcioGpuWgpuWrapperShaderModuleArtifact,
    OcioGpuWgpuWrapperShaderModuleArtifactCache,
    OcioGpuWgpuWrapperShaderModuleArtifactCacheDiagnostics,
    OcioGpuWgpuWrapperShaderModuleArtifactError, OcioGpuWgpuWrapperShaderModuleCache,
    OcioGpuWgpuWrapperShaderModuleCacheDiagnostics, OcioGpuWgpuWrapperShaderModules,
    OcioGpuWgpuWrapperShaderSourceArtifact,
};
pub use prepared_visual_execution::{
    execute_prepared_visual_closure, PreparedVisualExecutionAdapter, PreparedVisualExecutionError,
    PreparedVisualExecutionNodeInputs, PreparedVisualExecutionStructureError,
};
pub use prepared_visual_frame_closure::{
    asset_simulation_revision, prepare_bound_clip_effect_input_closure,
    prepare_bound_visual_frame_closure, prepare_bound_visual_frame_closure_for_targets,
    prepare_nested_visual_frame_closure, prepare_visual_frame_closure,
    PreparedAuxiliaryVisualSource, PreparedAuxiliaryVisualUnavailable, PreparedSimulationPicture,
    PreparedVisualAuxiliaryAddress, PreparedVisualAuxiliaryKey, PreparedVisualChildCanvasPolicy,
    PreparedVisualFrameClosure, PreparedVisualFrameClosureError, PreparedVisualFrameClosureRequest,
    PreparedVisualFrameEvaluation, PreparedVisualFrameInvocation, PreparedVisualFrameNode,
    PreparedVisualFrameNodeId, PreparedVisualFrameSourceContext, PreparedVisualFrameTarget,
    PreparedVisualInstanceStep, PreparedVisualNestedBinding, PreparedVisualNestedInstanceStep,
    PreparedVisualNestedSample, SimulationConsumer, SimulationPictureHost, SimulationVisualInput,
};
pub use prepared_visual_program::{
    prepared_visual_author_fingerprint, PreparedAuxiliaryConsumerLocation,
    PreparedClipEffectInputSample, PreparedGradeAssignmentScope,
    PreparedVisualAuthorFingerprintError, PreparedVisualAuthorSnapshotIdentity,
    PreparedVisualEffectBlocker, PreparedVisualFrameReachability,
    PreparedVisualMaterializationContract, PreparedVisualNestedDemand, PreparedVisualNestedRange,
    PreparedVisualNestedRangeDemand, PreparedVisualProgram, PreparedVisualProgramBindError,
    PreparedVisualProgramBinding, PreparedVisualProgramBindingError, PreparedVisualProgramCache,
    PreparedVisualProgramCacheConfig, PreparedVisualProgramCacheDiagnostics,
    PreparedVisualProgramDependencyError, PreparedVisualProgramDiagnostics,
    PreparedVisualProgramError, PreparedVisualRangeReachability, PreparedVisualTransitionBlocker,
    TimelineRegisteredTransitionPlan, DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_BYTES,
    DEFAULT_PREPARED_VISUAL_PROGRAM_CACHE_CAPACITY,
};
pub use prepared_visual_range_closure::{
    next_bound_prepared_visual_media_demand_frame, next_bound_prepared_visual_new_asset_frame,
    next_prepared_visual_media_demand_frame, prepare_bound_visual_range_closure,
    prepare_visual_range_closure, PreparedVisualRangeClosure, PreparedVisualRangeClosureError,
};
pub use program_scopes_gpu::{
    GpuProgramScopesBufferLayout, GpuProgramScopesError, GpuProgramScopesRecord,
    GpuProgramScopesRequest, GpuProgramScopesRuntime, GpuProgramScopesRuntimeDiagnostics,
};
pub use realtime_performance::{
    evaluate_realtime_visual_performance, RealtimePerformanceExecutionPolicy,
    RealtimePerformancePolicyError, RealtimeVisualAdapterIdentity, RealtimeVisualCheckRelation,
    RealtimeVisualFrameEvidence, RealtimeVisualPerformanceCheck,
    RealtimeVisualPerformanceObservation, RealtimeVisualPerformanceReport,
    RealtimeVisualPerformanceVerdict, RealtimeVisualQuantiles, RealtimeVisualScenarioId,
    RealtimeVisualStageQuantiles, RealtimeVisualWarmPathEvidence, RealtimeVisualWorkload,
    REALTIME_PERFORMANCE_EXECUTION_POLICY_ENV, REALTIME_VISUAL_PERFORMANCE_PROFILE,
    REALTIME_VISUAL_PERFORMANCE_REPORT_SCHEMA_VERSION,
    SEALED_REALTIME_PERFORMANCE_EXECUTION_POLICY,
};
pub use reference_output::{ReferenceOutputProgram, ReferenceOutputProgramError};
pub use resident_encode::{
    D3D12ResidentEncodeAdapter, D3D12ResidentEncodeAdapterDiagnostics,
    ResidentEncodeAdapterContract, ResidentEncodeAdapterCreateError, ResidentEncodeSubmissionError,
};
#[cfg(target_os = "linux")]
pub use resident_encode::{
    VulkanCudaResidentEncodeAdapter, VulkanCudaResidentEncodeAdapterDiagnostics,
};
pub use resolved_visual_identity::{resolved_visual_frame_identity, ResolvedVisualIdentityError};
pub use shot_match::{
    analyze_shot_match_frame, solve_shot_match, ShotMatchAnalysisError, ShotMatchSolution,
};
pub use signal_monitor::{
    GpuSignalMonitorError, GpuSignalMonitorRequest, GpuSignalMonitorRuntime,
    GpuSignalMonitorRuntimeDiagnostics,
};
pub use source_frame_preparation::{
    prepare_decoded_cpu_source_frame, CachedPreparedSourceFrame, DecodedCpuSourceFrame,
    DecodedCpuSourceReuseToken, PreparedSourceFrame, PreparedSourceFrameExecution,
    SourceFramePreparationError, SourceFramePreparationIntent,
};
pub use timeline_composite::{
    admit_timeline_render_plan_for_cpu_compositor, composite_path_diagnostics,
    composite_timeline_elements, composite_timeline_elements_color_frame,
    composite_timeline_elements_color_frame_with_diagnostics,
    composite_timeline_elements_color_frame_with_inputs, composite_timeline_elements_into,
    composite_timeline_input_f32_over_with_resources,
    composite_timeline_input_f32_over_with_resources_and_auxiliary,
    composite_timeline_input_f32_with_resources,
    composite_timeline_input_f32_with_resources_and_auxiliary, estimate_timeline_cpu_working_set,
    estimate_timeline_cpu_working_set_with_auxiliary, is_identity_transform,
    preflight_timeline_cpu_sequential_render, quantize_transform_signature,
    register_timeline_auxiliary_raster, timeline_auxiliary_frame_view,
    timeline_auxiliary_registration_geometry, timeline_plan_requires_continuity, GpuRoute,
    PreparedTimelineCompositeInput, TimelineAdjustmentLayer, TimelineAuxiliaryInputs,
    TimelineAuxiliarySide, TimelineCompositeBackground, TimelineCompositeColorPath,
    TimelineCompositeColorPathSummary, TimelineCompositeDiagnostics,
    TimelineCompositeDomainBlockerBreakdown, TimelineCompositeElement, TimelineCompositeError,
    TimelineCompositeExecutionDiagnostics, TimelineCompositeFrame, TimelineCompositeInputSource,
    TimelineCompositeLegacyBreakdown, TimelineCompositeOptions, TimelineCompositeScratch,
    TimelineCpuCompositeAdmission, TimelineCpuCompositePrecision, TimelineCpuExecutionPolicy,
    TimelineCpuWorkingSetDiagnostics, TimelineCpuWorkingSetError, TimelineCpuWorkingSetEstimate,
    TimelineCpuWorkingSetGrant, TimelineCrossDissolveLayer, TimelineEffectColorRuntime,
    TimelineMediaLayer, TimelineRegisteredTransitionLayer, TimelineSolidColorLayer,
    TimelineTransitionInput, TimelineTransitionInputScope,
};
pub use timeline_effect_routes::{
    PreparedTimelinePreviewEffectRoute, PreparedTimelinePreviewEffectRoutes,
    TimelinePreviewEffectRouteError,
};
pub use timeline_render_plan::{
    evaluate_prepared_registered_transition_backdrop_uncached,
    evaluate_prepared_transition_backdrop_elements_uncached, evaluate_prepared_transition_endpoint,
    evaluate_prepared_transition_endpoint_uncached, evaluate_prepared_transition_input_elements,
    evaluate_prepared_transition_input_elements_uncached, evaluate_prepared_visual_program,
    evaluate_prepared_visual_program_for_auxiliary_preview,
    evaluate_prepared_visual_program_with_session, prepare_auxiliary_clip_source,
    project_affine_to_sampled_extents, PreparedAuxiliaryClipSource,
    PreparedAuxiliaryClipSourceError, TimelineAdjustmentPlan, TimelineBasicTitlePlan,
    TimelineColorDiagnostic, TimelineCrossDissolvePlan, TimelineEvaluationDiagnostics,
    TimelineEvaluationRequest, TimelineGradePlan, TimelineMediaPlan, TimelineNestedSequencePlan,
    TimelineRenderColorTarget, TimelineRenderIntent, TimelineRenderPlan, TimelineRenderPlanElement,
    TimelineRenderQuality, TimelineRenderSettings, TimelineSolidColorPlan,
    TimelineTransitionInputPlan,
};
pub use timeline_temporal::{
    prepare_timeline_frame_execution_uncached, PreparedTimelineClipInputPlan,
    PreparedTimelineFrameExecution, PreparedTimelineTemporalMediaInput,
    PreparedTimelineTemporalTitleInput, TimelineFrameExecutionAuthority,
    TimelineFrameExecutionRequest, TimelineFramePreparationError, TimelinePictureSource,
    TimelineProcessorInputExecution, TimelineProcessorSources, TimelineTemporalDemandBatch,
    TimelineTemporalPreparationError, TimelineTemporalSource, TimelineTemporalSourceDemand,
    TimelineTemporalTitleImageDomain,
};
pub use viewer_backend_preparation::{
    ViewerBackendPreparationWorkerExit, ViewerGpuBackendPreparation,
    ViewerGpuBackendPreparationError, ViewerGpuBackendPreparationStatus,
};
pub use viewer_execution::{
    native_source_texture_format_from_decoded, native_video_sampling_from_decoded,
    viewer_gpu_alpha_composite_blocker, NativeVideoImportRuntime, ViewerGpuCpuYuvSource,
    ViewerGpuCrossDissolveLayer, ViewerGpuExecutionLayer, ViewerGpuMediaSource,
    ViewerGpuNativeSource, ViewerGpuSourceLayer, ViewerGpuTransitionInput,
    ViewerHeterogeneousGpuInput,
};
pub use viewer_retirement::{
    ViewerCpuYuvUploadWorkerExit, ViewerGpuExecutionRetirement, ViewerGpuRetirementReceipt,
};
pub use viewer_runtime::{
    ViewerGpuExecutionCpuStageTimings, ViewerGpuExecutionError, ViewerGpuExecutionGpuStage,
    ViewerGpuExecutionRecord, ViewerGpuExecutionRequest, ViewerGpuExecutionResidency,
    ViewerGpuExecutionRuntime, ViewerGpuExecutionRuntimeCreateError, ViewerGpuExecutionStageMarker,
    ViewerGpuNativeVideoFacts, ViewerGpuOutputPrecision, ViewerGpuPresentationOutputTakeError,
    ViewerHeterogeneousGpuCompletedBatch, ViewerHeterogeneousGpuSubmissionBatch,
};
pub use viewer_spatial::{GpuViewerSpatialRuntimeDiagnostics, ViewerSourceRect};
pub use viewer_working_set::{
    estimate_viewer_gpu_active_working_set, ViewerGpuActiveTextureDemand,
    ViewerGpuActiveWorkingSetAdmissionError, ViewerGpuActiveWorkingSetDiagnostics,
    ViewerGpuActiveWorkingSetEstimate, ViewerGpuActiveWorkingSetEstimateError,
    ViewerGpuActiveWorkingSetStage, ViewerGpuExecutionResourceGrant,
    PROFESSIONAL_REALTIME_VIEWER_MAX_ACTIVE_TEXTURES,
    PROFESSIONAL_REALTIME_VIEWER_MAX_ACTIVE_TEXTURE_BYTES,
    PROFESSIONAL_REALTIME_VIEWER_MAX_IDLE_PER_CONTRACT,
    PROFESSIONAL_REALTIME_VIEWER_MAX_IDLE_TEXTURE_BYTES,
};
#[cfg(feature = "validation")]
pub use visual_execution_validation::{
    prepared_visual_execution_semantic_trace, PreparedVisualExecutionEffectRequestTrace,
    PreparedVisualExecutionInstanceStepTrace, PreparedVisualExecutionNestedBindingTrace,
    PreparedVisualExecutionNodeTrace, PreparedVisualExecutionSampleTrace,
    PreparedVisualExecutionSemanticTrace, PreparedVisualExecutionTemporalBatchTrace,
    PreparedVisualExecutionTemporalSourceKindTrace, PreparedVisualExecutionTemporalSourceTrace,
};
pub use working_float_policy::{
    product_gpu_working_bytes_per_pixel, product_gpu_working_texture_device_features,
    product_gpu_working_texture_format, GpuWorkingFloat16ImplementationQualification,
    GpuWorkingFloatAdapterAdmissionError, GpuWorkingFloatBlockers, GpuWorkingFloatDecision,
    GpuWorkingFloatDecisionReason, GpuWorkingFloatFormat, GpuWorkingFloatPerformanceEvidence,
    GpuWorkingFloatPolicy, GpuWorkingFloatPreference, GpuWorkingFloatQualityEvidence,
    PRODUCT_GPU_WORKING_FLOAT_DECISION, PRODUCT_GPU_WORKING_FLOAT_POLICY,
    PRODUCT_GPU_WORKING_TEXTURE_USAGES,
};
mod basic_title;
pub use basic_title::{
    basic_title_raster_request_identity, project_basic_title_transform, BasicTitleFontQuery,
    BasicTitleImageDomain, BasicTitleRasterDiagnostics, BasicTitleRasterError,
    BasicTitleRasterFrame, BasicTitleRasterIdentity, BasicTitleRasterMetadata,
    BasicTitleRasterRequestIdentity, BasicTitleRasterizer, PreparedBasicTitleFontFace,
    PreparedBasicTitleFontSet,
};

pub use context::NativeEffectFrontier;

#[cfg(target_os = "macos")]
pub use resident_encode::{MetalResidentEncodeAdapter, MetalResidentEncodeAdapterDiagnostics};
