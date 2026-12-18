//! # mondrian-effects
//!
//! 高级效果系统：LUT 调色 / 滤镜 / 转场 / 蒙版

pub mod adjustment;
pub use mondrian_core::EffectPassBlendPolicy;
pub mod alpha_contract;
mod float_frame;
pub use alpha_contract::{
    ColorFrameAlphaFormats, EffectAlphaConsumer, EffectAlphaContract, EffectAlphaOutputContract,
};
pub use float_frame::{
    blend_float_frames_controlled, blend_float_frames_in_place, blend_float_samples_controlled,
    convert_alpha_sample, materialize_finite_coverage_controlled, materialize_straight_coverage,
    mix_float_frames_controlled, normal_over_output_alpha, over_float_sample,
    validate_float32_frame_storage, EffectAlphaConversionFailure, EffectFloatFrame,
    EffectFloatFrameError, EffectFloatFrameView,
};
pub mod chroma_key;
pub mod color_curves;
pub mod coverage;
pub mod effect;
mod project_properties;
pub use project_properties::{rebind_effect_project_geometry, EffectProjectPropertyInitializer};
pub mod execution;
pub mod execution_contract;
pub mod execution_planning;
mod execution_session;
pub mod extension_contract;
pub mod extension_sdk;
pub mod gamut_mapping;
pub mod gpu_plan;
pub mod graph;
pub mod hdr_grading;
pub mod heterogeneous_execution;
pub mod hsl;
mod image_support;
pub mod lut;
pub mod mask;
pub mod mask_raster;
pub mod prepared;
pub mod primary_grade;
mod processor_feedback;
pub use image_support::{EffectImageSupport, EffectImageSupportError};
mod processor_image_layout;
mod processor_question;
pub use processor_feedback::*;
pub use processor_image_layout::{
    EffectFloatImage, EffectFloatImageInput, EffectFloatImageLayout, EffectFloatImageOutput,
    EffectFloatImageRegion, EffectFloatImageView,
};
mod processor_residency;
mod sequential_render;
pub use processor_residency::{
    EffectFloatProcessorFactory, EffectFloatProcessorInputRole, EffectFloatProcessorInstance,
    EffectFloatProcessorPreparation, EffectFloatProcessorSizing, EffectFloatProcessorStorage,
    EffectImageScaleRequirement, EffectProcessorControl, EffectProcessorHostResourceRefusal,
    EffectProcessorHostResourceRefusalReceipt, EffectProcessorInputClock,
    EffectProcessorInputImage, EffectProcessorInputPreparation,
    EffectProcessorInputPreparationContext, EffectProcessorInputPreparationWork,
    EffectProcessorInputRegion, EffectProcessorInputRequest, EffectProcessorInputService,
    EffectProcessorInputSupport, EffectProcessorInputWork, EffectProcessorInvocationError,
    EffectProcessorNamedInputBinding, EffectProcessorOccurrenceId, EffectProcessorOccurrenceKind,
    EffectProcessorResources, EffectProcessorRetention, EffectProcessorSharedInput,
    EffectProcessorStopReason, EffectProcessorTransientMemoryRefusal, PreparedEffectProcessorInput,
    ResolvedEffectProcessorInput,
};
pub use sequential_render::{
    EffectSequentialFrameRange, EffectSequentialRender, EffectSequentialRenderError,
    EffectSequentialRenderPreflight, EffectSequentialRenderScope,
};
pub mod qualifier;
pub mod temporal_execution;
pub mod tracking;
pub mod transition;

pub use adjustment::{
    blend_rgba_f32_pixel, blend_rgba_f32_pixel_seeded, blend_rgba_pixel, blend_rgba_pixel_seeded,
};
pub use chroma_key::{ChromaKeyError, PreparedChromaKey};
pub use color_curves::{
    ColorCurvesAuthoring, ColorCurvesMode, PreparedColorCurves, COLOR_CURVE_SAMPLE_COUNT,
    COLOR_CURVE_SAMPLE_ROWS,
};
pub use coverage::{has_positive_coverage, mix_straight_rgba, straight_rgba_from_premultiplied};
pub use effect::{
    build_effect_render_graph, compile_clip_effect_graph, effect_category_tree, effect_definition,
    effect_definition_by_key, effect_display_name, effect_library_types, effect_registry_revision,
    instantiate_effect_node, instantiate_effect_node_with_project_geometry,
    instantiate_video_transition_definition, prepare_video_transition_evaluator,
    register_effect_definition, register_effect_definition_if_absent,
    video_transition_library_definitions, CustomEffectProcessorBinding, EffectCacheKeyBuilder,
    EffectCachePolicy, EffectCategoryNode, EffectColorDomain, EffectColorDomainContract,
    EffectDefinition, EffectDefinitionError, EffectEvalContext, EffectFrameContext,
    EffectFrameContextError, EffectGraphBuildError, EffectGraphBuilder, EffectGraphPreparer,
    EffectImageInputDeclaration, EffectImageInputFactoryPreparer, EffectImageInputNominalRange,
    EffectImageInputPort, EffectImageInputRenderParamsBuilder, EffectInstantiationError,
    EffectNode, EffectNodeExt, EffectPreparationContext, EffectProjectGeometry,
    EffectProjectGeometryError, EffectRenderOp, EffectRenderParamsBuilder, EffectRenderPlan,
    EffectResourceDependency, EffectResourceRecovery, EffectTransitionEvalContext,
    EffectTransitionRenderParamsBuilder, EffectType, PreparedEffectEvaluator,
    PreparedEffectImageInputs, PreparedLut3D, PreparedVideoTransitionEvaluator,
};
pub use execution::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_pass,
    apply_compiled_effect_graph_pass_rgba_f32,
    apply_compiled_effect_graph_pass_rgba_f32_with_domain_processor,
    apply_compiled_effect_graph_rgba_f32,
    apply_compiled_effect_graph_rgba_f32_with_domain_processor,
    compiled_effect_graph_has_resolvable_rgba_f32_domain,
    compiled_effect_graph_has_rgba_f32_execution_shape, compiled_effect_graph_supports_rgba_f32,
    compiled_effect_graph_supports_rgba_f32_with_domain_processor,
    CustomEffectFloatRenderProcessor, CustomEffectRenderProcessor, EffectDomainProcessor,
    EffectDomainProcessorCacheKey, EffectExecutionError, EffectFloatExecutionError,
    EffectFloatUnsupportedReason,
};
pub use execution_contract::{
    EffectDeterminism, EffectExecutionAdmissionError, EffectExecutionContract,
    EffectExecutionContractError, EffectExecutionContractViolation, EffectExecutionEnvelope,
    EffectExecutionMode, EffectExecutionModes, EffectGraphTopology, EffectProcessingBackend,
    EffectProcessingBackends, EffectResourceLifetime, EffectRoiPropagation, EffectStateModel,
    EffectTemporalInputExtent, EffectTemporalSpan, EffectWorkingPrecision,
};
pub use execution_planning::{
    EffectExecutionDemand, EffectExecutionDemandError, EffectExecutionEnvironment,
    EffectExecutionEnvironmentError, EffectExecutionLane, EffectExecutionLaneId,
    EffectExecutionModeObligation, EffectExecutionObligations, EffectExecutionTransfer,
    EffectFrameExtent, EffectInputRoi, EffectLinearStagePlacement, EffectLinearStagePlacementError,
    EffectLinearStagePlacementStep, EffectPixelRoi, EffectRoiHalo, EffectTemporalBoundary,
    EffectTemporalDirection, EffectTemporalWindow, EffectWorkingPrecisions,
};
pub use execution_session::{
    EffectExecutionSession, EffectExecutionSessionConfig, EffectExecutionSessionDiagnostics,
};
pub use extension_contract::{
    effect_extension_runtime_status, EffectExtensionApiVersion, EffectExtensionContract,
    EffectExtensionLibraryPolicy, EffectExtensionRuntimeFailurePolicy,
    EffectExtensionRuntimeStatus, CURRENT_EFFECT_EXTENSION_API_VERSION,
};
pub use extension_sdk::{EffectExtensionDefinitionBuilder, EffectGraphDsl};
pub use gamut_mapping::{GamutCompressionGrade, GamutMappingError, HighlightRecoveryGrade};
pub use gpu_plan::{
    get_or_lower_effect_graph_to_gpu_plan, lower_effect_graph_node_to_gpu_point_plan,
    lower_effect_graph_nodes_to_gpu_plan, lower_effect_graph_to_gpu_plan, CompiledEffectGpuPlan,
    EffectGpuPlanBlocker, EffectGpuPointOp, MAX_FUSED_GPU_EFFECT_OPS,
};
pub use graph::{
    compile_reference_effect_graph, compile_reference_effect_graph_in_domain,
    compile_reference_render_graph, identity_compiled_effect_graph, prepare_effect_graph_topology,
    CompiledEffectDomainPlan, CompiledEffectGraph, CompiledEffectStageBinding, EffectDomainBlocker,
    EffectDomainBlockerKind, EffectDomainTransition, EffectGraphBuilderState, EffectGraphNode,
    EffectGraphNodeId, EffectGraphNodeKind, EffectGraphValue, EffectRenderGraph,
    PreparedEffectGraphTopology,
};
pub use hdr_grading::{
    HdrGradingAuthoring, HdrGradingError, HdrGradingZone, HdrZoneControl, PreparedHdrGrading,
    HDR_GRADING_MAX_STOPS, HDR_GRADING_MIN_STOPS, HDR_GRADING_SAMPLE_COUNT,
    HDR_GRADING_SAMPLE_ROWS, HDR_GRADING_ZONE_COUNT,
};
pub use heterogeneous_execution::{
    plan_effect_graph_value_execution, CompiledEffectValueExecutionPlan,
    EffectAlphaMaterializationAdmission, EffectCompletionToken, EffectGpuFrameDevice,
    EffectGpuFrontierFrame, EffectGpuFrontierOutput, EffectGpuFrontierRequest,
    EffectGraphExecutionBudget, EffectGraphExecutionBudgetKind, EffectGraphExecutionPlanError,
    EffectGraphExecutionRequest, EffectGraphExecutionStep, EffectMaterializationId,
    EffectPlannedAlpha, EffectPlannedValueFormat, EffectValueFormat, EffectValueMaterialization,
    EffectValueResidency, HeterogeneousCpuCompletionEvidence, HeterogeneousCpuExecutionStopReason,
    HeterogeneousCpuTransferEvidence, HeterogeneousEffectShapeIdentity, HeterogeneousFrontierFrame,
    PreparedHeterogeneousCpuCompletion, PreparedHeterogeneousEffectWork,
    PreparedHeterogeneousEffectWorkError, PreparedHeterogeneousGpuDispatch,
    PreparedHeterogeneousGpuStep, PreparedHeterogeneousGpuSuffix,
};
pub use hsl::{HslGrade, HslGradeError};
pub use lut::{
    Lut3D, LutLibrary, LutLibraryEntry, LutPreparationCache, LutPreparationCacheConfig,
    LutPreparationCacheDiagnostics,
};
pub use mask::{
    BezierPoint, MaskComponent, MaskEvaluation, MaskId, MaskOp, MaskShape, MaskShapeInterpolation,
    MaskShapeKeyframe, MAX_MASK_PATH_POINTS,
};
pub use mask_raster::{rasterize_mask_shape, MaskRasterError, PreparedMaskRaster};
pub use prepared::{
    EffectDependencyCheckError, EffectProgramDependencyIdentity, PreparedEffectInput,
    PreparedEffectProgram, PreparedEffectStack, PreparedGradeGraph,
};
pub use primary_grade::{AscCdlGrade, PrimariesGrade, PrimaryGradeError, WhiteBalanceGrade};
pub use qualifier::{
    PreparedQualifier, QualifierAuthoring, QualifierError, QualifierMode,
    MAX_QUALIFIER_BLUR_RADIUS, MAX_QUALIFIER_DENOISE_RADIUS,
};
pub use temporal_execution::{
    collect_temporal_frame_demands, prepare_temporal_frame_execution,
    prepare_temporal_frame_program, EffectExecutionContinuity, EffectFrameTileF32,
    EffectTemporalExecutionError, EffectTemporalExecutionOutput, EffectTemporalExecutionRequest,
    EffectTemporalFrameDemandBatch, EffectTemporalFrameProvider, EffectTemporalFrameProviderError,
    EffectTemporalFrameRequest, EffectTemporalSourceIdentity, PreparedEffectTemporalExecution,
    PreparedEffectTemporalProgram, PreparedTemporalFrameSet, PreparedTemporalFrameSetError,
};
pub use tracking::{
    canonicalize_tracking_shape, track_frame_pair, transform_tracking_shape, TrackingError,
    TrackingFrame, TrackingObservation, TrackingQuality, TrackingRegion, TrackingTransform,
};
pub use transition::Transition;

pub use processor_question::{
    EffectProcessorGuiActionFeedback, EffectProcessorGuiActionReceipt, EffectProcessorGuiAdmission,
    EffectProcessorGuiPresence, EffectProcessorGuiState, EffectProcessorLiveQuestion,
    EffectProcessorQuestionId, EffectProcessorQuestionReceipt, EffectProcessorQuestionReply,
    EffectProcessorQuestionService, EffectProcessorQuestionState, EffectProcessorQuestionView,
};

#[cfg(test)]
mod image_scale_admission_tests;
