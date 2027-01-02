//! 后台渲染队列

#[cfg(test)]
pub(crate) use package_delivery::run_dcp_package_validator;
mod diagnostics;
pub use diagnostics::*;
mod package_delivery;
use package_delivery::execute_professional_delivery_export;
mod smart_render;
use smart_render::*;
mod gpu_visual;
use gpu_visual::*;
mod cpu_visual;
use cpu_visual::render_prepared_visual_node_into;
mod source_preparation;
use source_preparation::*;
mod temporal;
use temporal::*;
mod transition_inputs;
use transition_inputs::*;
mod auxiliary;
mod clean_plate;
mod data_planes;
mod displacement;
mod grain_calibration;
mod probe;
mod stage_input;
pub use probe::{render_probe_input, OfflinePictureSources};

mod audio_delivery;
mod audio_pcm;
mod final_broadcast_qc;
mod gpu_output;
use gpu_output::ExportGpuBoundaryInput;
mod st436;

use audio_delivery::{batch_stem_grants, ExportAudioDelivery};

#[cfg(test)]
use mondrian_audio::AudioContinuityEpoch;

use crate::audio_stems::{
    stem_file_name, stem_path, validate_and_write_audio_stem_manifest, AudioStemExpectation,
    AudioStemValidationContract,
};
use crate::delivery::{
    ffmpeg_audio_channel_layout, ResolvedExportArtifactEncoding, ResolvedExportDeliveryContract,
};
pub use crate::frame_contract::{ExportFrameContract, ExportFramePackingError};
use crate::image_sequence::{
    apply_ffmpeg_image_encoder_args, ffmpeg_frame_pattern, image_sequence_frame_contract,
    image_sequence_uses_associated_alpha, resolve_image_sequence_encoding,
    validate_and_write_manifest, ImageSequenceEncoderAdapter, ImageSequenceValidationContract,
};
#[cfg(test)]
use crate::preset::TimelineExportRange;
use crate::preset::{
    AudioCodecConfig, Container, ExportAlphaMode, ExportChromaSampling, ExportConfig,
    ExportOutputPolicy, HevcProfile, ProfessionalDeliveryProfile, TimelineExportSnapshot,
    VideoCodecConfig,
};
use crate::professional_delivery::{
    build_and_validate_package, encode_linear_rec709_as_dcdm_xyz12le,
    resolve_professional_delivery, DeliverableLayout, ImfTrackMetadata, PackageAssetId,
    PackageAssetRole, PackageElementId, PackageRelativePath, ProfessionalDeliveryToolchain,
    ProfessionalPackageBuildRequest, ProfessionalPackageDocumentIds, ProfessionalPackageTrack,
};
use crate::validator::{
    delivery_bit_depth_value, expected_audio_constraints, expected_video_encoding,
    validate_export_output_cancellable, ExpectedStream, ExpectedVideoConstraints,
    ExportValidationExpectations,
};
use crate::{
    PreparedTimelineAudioOutputSnapshot, PreparedTimelineAudioSnapshot,
    PreparedTimelineVisualSnapshot,
};
use jiff::Timestamp;
use mondrian_audio::{
    AudioDecodedSource, AudioLoudnessAnalyzer, AudioLoudnessReport, AudioMediaResolver,
    AudioProcessingMode, AudioProcessorResolver, AudioProgramDeliveryRuntime, AudioProgramRuntime,
    AudioRenderContract, AudioRenderRequest, AudioRuntimeResourceFootprint,
    AudioRuntimeResourceGrant, ResolvedAudioSource,
};
use mondrian_core::timeline_data::{AlphaInterpretation, TimelineClipExecutionRef};
use mondrian_core::types::{AssetId, ColorEngine, ColorSpace, FramePosition, Rational};
use mondrian_core::{
    legalize_encoded_rgba_f32, AudioChannelLayout, AudioSamplePosition, AudioSampleRate,
    AudioSampleRounding, AudioSourceComponentId, ColorFrameAlpha, ExecutionCancellationToken,
    FrameRounding, Resolution, ResolvedPictureGeometry, SequenceId, SignalComplianceContract,
    SignalLegalizer, TimelineTime, TimelineTimeRange, WorkingColorSpace, WorkingRgbaF32Frame,
};
use mondrian_effects::{
    identity_compiled_effect_graph, EffectExecutionContinuity, EffectExecutionSessionConfig,
    EffectFrameExtent, EffectFrameTileF32, EffectProcessingBackend, EffectProcessorControl,
    EffectTemporalSourceIdentity, EffectWorkingPrecision, PreparedTemporalFrameSet,
};
#[cfg(target_os = "linux")]
use mondrian_media::CudaResidentHevcEncoderSession;
#[cfg(target_os = "windows")]
use mondrian_media::D3D12ResidentHevcEncoderSession;
use mondrian_media::FfmpegCommand as Command;
#[cfg(test)]
use mondrian_media::PreviewDecodeSessionDisposition;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use mondrian_media::ResidentVideoEncoderConfig;
#[cfg(target_os = "macos")]
use mondrian_media::VideoToolboxResidentVideoEncoderSession;
use mondrian_media::{
    run_supervised_command, DecodedVideoRange, DecodedVideoRangeContract, MediaFileFingerprint,
    PreviewDecodeAccessMode, PreviewDecodeDiagnostics, PreviewDecodeOutcome, PreviewDecodeRequest,
    PreviewDecodeSessionContext, PreviewSourceColorContract, ResidentEncodeBitDepth,
    ResidentEncodeCodec, ResidentEncodeColorimetry, SupervisedChild, SupervisedProcessError,
    SupervisedProcessPolicy, SupervisedStreamCapture, VideoColorDiagnosticIssueAggregate,
};
use mondrian_media::{AudioSourceCache, AudioSourceCacheConfig, AudioSourceCacheShutdownEvidence};
use mondrian_renderer::{
    choose_spatial_chain_for_plan,
    color::{
        GpuColorBackendContext, GpuColorExecutionSession, GpuProgramInput, GpuProgramOutputError,
        ProgramOutputBoundary, ProgramOutputModule, ProgramOutputRole, RenderColorStageDiagnostics,
        RenderColorStageGpuBlockerBreakdown, SourceColorModule, WorkingColorModule,
    },
    color_report_vocab, execute_prepared_visual_closure, prepare_bound_clip_effect_input_closure,
    prepare_bound_visual_frame_closure_for_targets, prepare_decoded_cpu_source_frame,
    project_affine_to_sampled_extents, project_basic_title_transform, BasicTitleRasterizer,
    ColorFrameResidency, CpuColorFrame, GpuColorFrameHandle, GpuColorFrameReadbackPlan,
    GpuColorFrameTextureFormat, GpuColorFrameWgpuResourcePool,
    GpuColorFrameWgpuResourcePoolOptions, GpuContext, GpuResidentEncoderInputLease, GpuRoute,
    GpuVisualFrameElement, GpuVisualFrameExecutionResourceGrant, GpuVisualFrameExecutor,
    GpuVisualFrameRecord, GpuVisualFrameRequest, GpuVisualFrameSource, GpuVisualSourceLayer,
    GpuVisualSpatialPlan, GpuVisualTransitionInput, GpuWorkingFloatDecision,
    HeterogeneousCpuPrefixSource, HeterogeneousGpuCompletedEvidence,
    HeterogeneousGpuCompletedFrame, HeterogeneousGpuContinuationError,
    HeterogeneousGpuContinuationRequest, HeterogeneousGpuContinuationRuntime,
    PreparedClipEffectInputSample, PreparedSourceFrame, PreparedVisualChildCanvasPolicy,
    PreparedVisualExecutionAdapter, PreparedVisualExecutionError,
    PreparedVisualExecutionNodeInputs, PreparedVisualFrameClosure,
    PreparedVisualFrameClosureRequest, PreparedVisualFrameEvaluation,
    PreparedVisualFrameInvocation, PreparedVisualFrameNode, PreparedVisualFrameNodeId,
    PreparedVisualFrameTarget, PreparedVisualMaterializationContract, PreparedVisualNestedSample,
    PreparedVisualProgram, PreparedVisualProgramBinding, RenderColorTransformGpuOptions,
    RenderGpuOutputExecutionResourceGrant, SourceFramePreparationIntent, SpatialChainChoiceReason,
    TimelineAdjustmentLayer, TimelineBasicTitlePlan, TimelineCompositeColorPathSummary,
    TimelineCompositeDiagnostics, TimelineCompositeDomainBlockerBreakdown,
    TimelineCompositeElement, TimelineCompositeLegacyBreakdown, TimelineCompositeOptions,
    TimelineCompositeScratch, TimelineCpuCompositePrecision, TimelineCrossDissolveLayer,
    TimelineEffectColorRuntime, TimelineEvaluationRequest, TimelineFrameExecutionRequest,
    TimelineMediaLayer, TimelineMediaPlan, TimelineRenderPlanElement, TimelineSolidColorLayer,
    TimelineTemporalDemandBatch, TimelineTemporalSource, TimelineTransitionInput,
    TimelineTransitionInputPlan,
};
#[cfg(test)]
use mondrian_renderer::{
    PreparedVisualProgramCache, PreparedVisualProgramCacheConfig, RenderInputTransform,
};
use mondrian_storage::{
    DirectoryPublicationEvidence, DirectoryPublicationFailure, FilePublicationEvidence,
    FilePublicationFailure, FilePublicationMode, OwnedPublicationDirectory, OwnedPublicationFile,
};
use mondrian_timeline::sequence::{
    DeliveryBitDepth, InputColorResolutionSource, InputColorResolutionSourceCounts,
    ProgramColorContext, ResolvedInputColor, SequenceSettings, VideoRange,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::runtime::Builder as TokioRuntimeBuilder;

mod native_image_ranges;
mod native_image_sink;
mod processor_sources;
mod service;
#[cfg(feature = "validation")]
mod validation;
mod visual_effect_execution;
use processor_sources::ExportProcessorSources;
pub use service::*;
#[cfg(feature = "validation")]
pub use validation::{
    export_ordered_working_frame_validation, export_visual_frame_validation,
    export_visual_frame_validation_with_policy, ExportVisualFrameValidation,
    FrozenTimelineReferenceFrameSession,
};
use visual_effect_execution::{
    prepare_export_effect_frame_plan, ExportHeterogeneousRouteContract,
    PreparedExportHeterogeneousElement,
};
#[cfg(test)]
use visual_effect_execution::{ExportHeterogeneousEffectError, ExportHeterogeneousPlacement};

/// Resolve the export frame contract from the admitted delivery sample depth.
fn export_frame_contract(delivery: &ResolvedExportDeliveryContract) -> ExportFrameContract {
    match delivery.artifact {
        ResolvedExportArtifactEncoding::ImageSequence { format } => {
            image_sequence_frame_contract(format, delivery.pixel_format)
        }
        ResolvedExportArtifactEncoding::MediaFile { .. }
        | ResolvedExportArtifactEncoding::AudioStems { .. }
        | ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => {
            ExportFrameContract::from_bit_depth(delivery.bit_depth)
        }
    }
}

/// Renderer-owned CPU float/high-bit output boundary for export.
///
/// In production this is a transparent pass-through to the renderer's
/// `execute_cpu_output_boundary_float`. Test builds support failure injection
/// via `FORCE_FLOAT_BOUNDARY_FAILURE` so integration tests can exercise the
/// high-precision fail-closed branch without mocking the color engine.
fn cpu_output_boundary_float(
    frame: &CpuColorFrame,
    boundary: &ProgramOutputBoundary,
    session: &mut mondrian_renderer::RenderCpuColorExecutionSession,
) -> Result<
    mondrian_renderer::color::ProgramOutputFloat,
    mondrian_renderer::RenderColorTransformError,
> {
    #[cfg(test)]
    {
        if FORCE_FLOAT_BOUNDARY_FAILURE.with(|cell| cell.get()) {
            return Err(
                mondrian_renderer::RenderColorTransformError::UnsupportedStagePlan {
                    reason: "test-injected float boundary failure",
                },
            );
        }
    }
    ProgramOutputModule::execute_cpu_float(frame, boundary, session)
}

/// Flatten residual coverage in the working color space before the delivery
/// transform. A pass can change alpha after the compositor's initial black.
fn flatten_cpu_delivery_frame(
    frame: CpuColorFrame,
    cancellation: &ExecutionCancellationToken,
) -> Result<CpuColorFrame, String> {
    use mondrian_core::ColorFrameAlpha;

    if frame.descriptor().alpha == ColorFrameAlpha::Opaque {
        return Ok(frame);
    }
    let mut frame = frame.into_rgba_f32();
    for chunk in frame.data.chunks_mut(4096) {
        if cancellation.is_canceled() {
            return Err("opaque CPU delivery canceled".into());
        }
        for sample in chunk {
            let [r, g, b, _] = mondrian_effects::convert_alpha_sample(
                *sample,
                frame.alpha,
                ColorFrameAlpha::PremultipliedFloat,
            )
            .map_err(|error| format!("cannot flatten CPU delivery over black: {error}"))?;
            *sample = [r, g, b, 1.];
        }
    }
    frame.alpha = ColorFrameAlpha::Opaque;
    Ok(CpuColorFrame::working(frame))
}

#[cfg(test)]
thread_local! {
    /// Test-only flag that forces `cpu_output_boundary_float` to return
    /// `Err`, exercising the high-precision fail-closed branch in real render code.
    static FORCE_FLOAT_BOUNDARY_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Test-only flag that forces export GPU output scheduling to fail before runtime access.
    static FORCE_GPU_BOUNDARY_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// GPU visual execution is opt-in per test so the parallel unit suite does
    /// not compile the large compositor shader on dozens of D3D devices at once.
    static ENABLE_GPU_VISUAL_EXECUTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Guard that sets and clears `FORCE_FLOAT_BOUNDARY_FAILURE` for the duration
/// of a scope, ensuring the flag is always reset even on panic.
#[cfg(test)]
struct FloatBoundaryFailureGuard;

#[cfg(test)]
impl FloatBoundaryFailureGuard {
    fn activate() -> Self {
        FORCE_FLOAT_BOUNDARY_FAILURE.with(|cell| cell.set(true));
        FloatBoundaryFailureGuard
    }
}

#[cfg(test)]
impl Drop for FloatBoundaryFailureGuard {
    fn drop(&mut self) {
        FORCE_FLOAT_BOUNDARY_FAILURE.with(|cell| cell.set(false));
    }
}

#[cfg(test)]
struct GpuBoundaryFailureGuard;

#[cfg(test)]
impl GpuBoundaryFailureGuard {
    fn activate() -> Self {
        FORCE_GPU_BOUNDARY_FAILURE.with(|cell| cell.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for GpuBoundaryFailureGuard {
    fn drop(&mut self) {
        FORCE_GPU_BOUNDARY_FAILURE.with(|cell| cell.set(false));
    }
}

#[cfg(test)]
struct GpuVisualExecutionGuard;

#[cfg(test)]
impl GpuVisualExecutionGuard {
    fn activate() -> Self {
        ENABLE_GPU_VISUAL_EXECUTION.with(|cell| cell.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for GpuVisualExecutionGuard {
    fn drop(&mut self) {
        ENABLE_GPU_VISUAL_EXECUTION.with(|cell| cell.set(false));
    }
}

struct ExportGpuOutputBackend {
    context: Arc<GpuContext>,
    device_local_bytes: Option<u64>,
    runtime: GpuColorExecutionSession,
    visual: Option<GpuVisualFrameExecutor>,
    heterogeneous_runtime: HeterogeneousGpuContinuationRuntime,
    native_import: Option<mondrian_renderer::NativeVideoImportRuntime>,
    clean_plate: Option<Arc<mondrian_renderer::clean_plate::CleanPlateGpu>>,
    displacement: Option<Arc<mondrian_renderer::time_displacement_gpu::TimeDisplacementGpu>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
struct ExportGpuOutputAttemptOutcome {
    pipe_bytes: Vec<u8>,
    stage_diagnostics: RenderColorStageDiagnostics,
}

struct ExportGpuResidentOutputAttemptOutcome {
    source: GpuResidentEncoderInputLease,
    stage_diagnostics: RenderColorStageDiagnostics,
}

const EXPORT_GPU_READBACK_TIMEOUT: Duration = Duration::from_secs(30);
const EXPORT_GPU_READBACK_POLL_SLICE: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExportGpuOutputExecutionError {
    Fallback(ExportGpuOutputFallbackReason),
    Packing(ExportFramePackingError),
    Canceled,
    DeviceTimedOut,
}

impl From<ExportGpuOutputFallbackReason> for ExportGpuOutputExecutionError {
    fn from(reason: ExportGpuOutputFallbackReason) -> Self {
        Self::Fallback(reason)
    }
}

impl From<ExportFramePackingError> for ExportGpuOutputExecutionError {
    fn from(error: ExportFramePackingError) -> Self {
        Self::Packing(error)
    }
}

#[derive(Debug, thiserror::Error)]
enum ExportHeterogeneousGpuExecutionError {
    #[error("export heterogeneous GPU backend is unavailable: {reason:?}")]
    BackendUnavailable {
        reason: ExportGpuOutputFallbackReason,
    },
    #[error(transparent)]
    Continuation(Box<HeterogeneousGpuContinuationError>),
}

impl From<HeterogeneousGpuContinuationError> for ExportHeterogeneousGpuExecutionError {
    fn from(error: HeterogeneousGpuContinuationError) -> Self {
        Self::Continuation(Box::new(error))
    }
}

enum ExportGpuExecutionRuntimeState {
    Cold,
    Ready {
        device_generation: u64,
        backend: Box<ExportGpuOutputBackend>,
    },
    Backoff {
        attempt_generation: u64,
    },
}

enum ExportGpuAdapterEvidenceState {
    Cold,
    Ready(crate::hardware_encoding::ActiveGraphicsAdapterIdentity),
    Unavailable,
}

struct ExportGpuExecutionRuntime {
    attempt_generation: u64,
    next_device_generation: u64,
    resource_pool_options: GpuColorFrameWgpuResourcePoolOptions,
    visual_active_grant: GpuVisualFrameExecutionResourceGrant,
    active_output_grant: RenderGpuOutputExecutionResourceGrant,
    adapter_evidence: ExportGpuAdapterEvidenceState,
    state: ExportGpuExecutionRuntimeState,
}

impl Default for ExportGpuExecutionRuntime {
    fn default() -> Self {
        Self {
            attempt_generation: 0,
            next_device_generation: 1,
            resource_pool_options: GpuColorFrameWgpuResourcePoolOptions {
                max_per_contract: 1,
                max_retained_bytes: 96 * 1024 * 1024,
            },
            visual_active_grant: GpuVisualFrameExecutionResourceGrant::new(
                2 * 1024 * 1024 * 1024,
                128,
            ),
            active_output_grant: RenderGpuOutputExecutionResourceGrant::new(1024 * 1024 * 1024, 4),
            adapter_evidence: ExportGpuAdapterEvidenceState::Cold,
            state: ExportGpuExecutionRuntimeState::Cold,
        }
    }
}

#[derive(Debug)]
pub(crate) struct DurableExportPublication {
    output_path: PathBuf,
}

impl DurableExportPublication {
    fn from_storage(evidence: FilePublicationEvidence) -> Self {
        Self {
            output_path: evidence.published_path().to_path_buf(),
        }
    }

    fn from_directory_storage(evidence: DirectoryPublicationEvidence) -> Self {
        Self { output_path: evidence.path().to_path_buf() }
    }

    #[cfg(test)]
    fn synthetic(output_path: &Path) -> Self {
        Self {
            output_path: std::path::absolute(output_path)
                .unwrap_or_else(|_| output_path.to_path_buf()),
        }
    }

    fn into_terminal_evidence(self) -> ExportArtifactPublicationEvidence {
        ExportArtifactPublicationEvidence::Durable { output_path: self.output_path }
    }
}

#[derive(Debug)]
pub(crate) enum ExportPublicationFailure {
    BeforeNamespace {
        output_path: PathBuf,
        retained_partial_path: Option<PathBuf>,
        detail: String,
    },
    DurabilityUnconfirmed {
        output_path: PathBuf,
        detail: String,
    },
    NamespaceIndeterminate {
        output_path: PathBuf,
        retained_partial_path: Option<PathBuf>,
        detail: String,
    },
}

impl ExportPublicationFailure {
    fn from_storage(
        failure: FilePublicationFailure,
        output_path: &Path,
        retained_partial_path: Option<PathBuf>,
    ) -> Self {
        match failure {
            FilePublicationFailure::BeforeNamespace(error) => Self::BeforeNamespace {
                output_path: output_path.to_path_buf(),
                retained_partial_path,
                detail: format!("{error:#}"),
            },
            FilePublicationFailure::DurabilityUnconfirmed(error) => Self::DurabilityUnconfirmed {
                output_path: error.published_path().to_path_buf(),
                detail: error.to_string(),
            },
            FilePublicationFailure::NamespaceIndeterminate(error) => Self::NamespaceIndeterminate {
                output_path: error.intended_path().to_path_buf(),
                retained_partial_path: error
                    .retained_new_path()
                    .map(Path::to_path_buf)
                    .or(retained_partial_path),
                detail: error.to_string(),
            },
        }
    }

    fn from_directory_storage(
        failure: DirectoryPublicationFailure,
        output_path: &Path,
        retained_partial_path: Option<PathBuf>,
    ) -> Self {
        match failure {
            DirectoryPublicationFailure::BeforeNamespace(error) => Self::BeforeNamespace {
                output_path: output_path.to_path_buf(),
                retained_partial_path,
                detail: format!("{error:#}"),
            },
            DirectoryPublicationFailure::DurabilityUnconfirmed { path, source } => {
                Self::DurabilityUnconfirmed { output_path: path, detail: source.to_string() }
            }
            DirectoryPublicationFailure::NamespaceIndeterminate {
                intended_path,
                retained_staging_path,
                source,
            } => Self::NamespaceIndeterminate {
                output_path: intended_path,
                retained_partial_path: retained_staging_path.or(retained_partial_path),
                detail: source.to_string(),
            },
        }
    }
}

enum ProducedArtifactValidation {
    MediaFile(Box<ExportValidationExpectations>),
    ImageSequence {
        contract: ImageSequenceValidationContract,
        cpu: mondrian_renderer::TimelineCpuVisualExecutionLease,
    },
}

#[derive(Debug)]
pub(crate) enum JobExecutionResult {
    /// A reversible preparation/render/encode sub-operation succeeded.
    ///
    /// This is never a terminal queue outcome and cannot authorize a
    /// deliverable or `Completed` job state.
    ReversibleWorkCompleted,
    /// The validated deliverable was durably published. The contained
    /// evidence is the only authority for a successful terminal state.
    Published(DurableExportPublication),
    /// Publication reached one typed non-success terminal result.
    PublicationFailed(ExportPublicationFailure),
    /// Execution ended without publishing a new deliverable.
    Failed(String),
    /// Cancellation was observed before the irreversible publication point.
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportExecutionOwnerEvent {
    AudioSourceStarted,
    AudioSourceClosed { all_resources_released: bool },
}

/// Queue-internal execution adapter.
///
/// Implementations must visit the supplied execution Gate at every declared
/// safe frame, audio-block, and phase boundary. After the Gate admits
/// `Publishing`, cancellation must no longer change the terminal disposition
/// from the result of irreversible publication.
pub(crate) trait ExportExecutor: Send + Sync + 'static {
    fn execute(
        &self,
        job: &RenderJob,
        cancel: &ExecutionCancellationToken,
        execution_gate: &service::ExportExecutionGate,
        report: &mut dyn FnMut(ExportProgress),
        report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
        report_owner: &mut dyn FnMut(ExportExecutionOwnerEvent),
    ) -> JobExecutionResult;
}

#[derive(Default)]
pub struct FfmpegExportExecutor;

impl ExportExecutor for FfmpegExportExecutor {
    fn execute(
        &self,
        job: &RenderJob,
        cancel: &ExecutionCancellationToken,
        execution_gate: &service::ExportExecutionGate,
        report: &mut dyn FnMut(ExportProgress),
        report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
        report_owner: &mut dyn FnMut(ExportExecutionOwnerEvent),
    ) -> JobExecutionResult {
        let mut audio_owner = ExportAudioSourceOwner::new(
            execution_gate.resource_policy().audio_source_cache,
            report_owner,
        );
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute_ffmpeg_export_job(
                job,
                cancel,
                execution_gate,
                report,
                report_diagnostics,
                &mut audio_owner,
            )
        }));
        let deadline = Instant::now()
            .checked_add(EXPORT_AUDIO_SOURCE_SHUTDOWN_TIMEOUT)
            .unwrap_or_else(Instant::now);
        let audio_closure = audio_owner.shutdown_until(deadline);
        match outcome {
            Ok(outcome) => finish_export_with_audio_closure(outcome, audio_closure),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

fn execute_ffmpeg_export_job(
    job: &RenderJob,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> JobExecutionResult {
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::preparing(0.01));
    if let Err(detail) = final_broadcast_qc::validate_admission(&job.config) {
        return JobExecutionResult::Failed(detail);
    }

    let final_output = job.config.output_path.as_path();
    if job.config.preset.audio_stem_format().is_some() {
        return execute_audio_stems_export(
            job,
            final_output,
            cancel,
            execution_gate,
            report,
            report_diagnostics,
            audio_owner,
        );
    }
    if job.config.preset.image_sequence_format().is_some() {
        return execute_image_sequence_export(
            job,
            final_output,
            cancel,
            execution_gate,
            report,
            report_diagnostics,
            audio_owner,
        );
    }
    if job.config.preset.professional_delivery().is_some() {
        return execute_professional_delivery_export(
            job,
            final_output,
            cancel,
            execution_gate,
            report,
            report_diagnostics,
            audio_owner,
        );
    }
    let staging =
        match OwnedPublicationFile::create_sibling(final_output, &format!("export-{}", job.id())) {
            Ok(staging) => staging,
            Err(error) => {
                return JobExecutionResult::Failed(format!(
                    "failed to reserve an exact sibling export object for {}: {error:#}",
                    final_output.display()
                ));
            }
        };
    let partial_output = staging.path().to_path_buf();
    let reservation = staging.release_for_external_writer();
    let mut validation_contract = None;
    let mut final_diagnostics = ExportJobDiagnostics::default();
    let outcome = execute_timeline_export(
        job,
        &job.config.timeline,
        TimelineExportOutput::MediaFile(partial_output.as_path()),
        &mut validation_contract,
        cancel,
        execution_gate,
        report,
        &mut |diagnostics| {
            final_diagnostics = diagnostics.clone();
            report_diagnostics(diagnostics);
        },
        audio_owner,
    );
    if !matches!(outcome, JobExecutionResult::ReversibleWorkCompleted) {
        return outcome;
    }
    if cancel.is_canceled() {
        return JobExecutionResult::Cancelled;
    }
    let staging = match reservation.reclaim() {
        Ok(staging) => staging,
        Err(error) => {
            return JobExecutionResult::Failed(format!(
                "encoded export no longer names its reserved partial object {}: {error:#}",
                partial_output.display()
            ));
        }
    };
    let Some(ProducedArtifactValidation::MediaFile(validation_expectations)) = validation_contract
    else {
        return JobExecutionResult::Failed(
            "encoded media export completed without its media-file validation contract".to_owned(),
        );
    };
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Validating, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::validating(0.99));
    match validate_export_output_cancellable(staging.path(), &validation_expectations, cancel) {
        Ok(_) => {}
        Err(error) if validation_failure_prevents_fallback(&error) => {
            return JobExecutionResult::Failed(format!("导出结果校验失败: {error}"));
        }
        Err(_) if cancel.is_canceled() => return JobExecutionResult::Cancelled,
        Err(error) => {
            return JobExecutionResult::Failed(format!("导出结果校验失败: {error}"));
        }
    }
    if job.config.broadcast_qc.is_some() {
        let delivery = match crate::delivery::resolve_export_delivery(
            &job.config.preset,
            &job.config.timeline.sequence.settings,
            &job.config.timeline.color_environment,
        ) {
            Ok(delivery) => delivery,
            Err(error) => return JobExecutionResult::Failed(error.to_string()),
        };
        let range =
            match compute_timeline_render_range_for_delivery(&job.config.timeline, &delivery) {
                Ok(range) => range,
                Err(error) => return JobExecutionResult::Failed(error),
            };
        if let Err(outcome) = final_broadcast_qc::verify(
            job,
            &staging,
            &validation_expectations,
            range.total_frames,
            cancel,
            &mut final_diagnostics,
            report_diagnostics,
        ) {
            return outcome;
        }
    }
    if let Err(reason) = validate_snapshot_media_revisions(&job.config.timeline) {
        return JobExecutionResult::Failed(reason);
    }
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::publishing(0.995));
    match finalize_export_output(staging, final_output, job.config.output_policy) {
        Ok(evidence) => JobExecutionResult::Published(evidence),
        Err(failure) => JobExecutionResult::PublicationFailed(failure),
    }
}

fn execute_audio_stems_export(
    job: &RenderJob,
    final_output: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> JobExecutionResult {
    if job.config.output_policy != ExportOutputPolicy::CreateNew {
        return JobExecutionResult::Failed(
            "audio-stem packages support CreateNew publication only".to_owned(),
        );
    }
    if let Err(reason) = validate_snapshot_media_revisions(&job.config.timeline) {
        return JobExecutionResult::Failed(reason);
    }
    let delivery = match crate::delivery::resolve_export_delivery(
        &job.config.preset,
        &job.config.timeline.sequence.settings,
        &job.config.timeline.color_environment,
    ) {
        Ok(delivery) => delivery,
        Err(error) => return JobExecutionResult::Failed(error.to_string()),
    };
    let range = match compute_timeline_render_range_for_delivery(&job.config.timeline, &delivery) {
        Ok(range) => range,
        Err(error) => return JobExecutionResult::Failed(error),
    };
    let Some(format) = job.config.preset.audio_stem_format() else {
        return JobExecutionResult::Failed(
            "audio-stem execution selected a non-stem preset".to_owned(),
        );
    };
    let Some(prepared_audio) =
        job.config.timeline.prepared_execution().and_then(|execution| execution.audio())
    else {
        return JobExecutionResult::Failed(
            "audio-stem export has no immutable Program Output closure".to_owned(),
        );
    };
    let staging = match OwnedPublicationDirectory::create_sibling(
        final_output,
        &format!("export-{}", job.id()),
    ) {
        Ok(staging) => staging,
        Err(error) => {
            return JobExecutionResult::Failed(format!(
                "failed to reserve audio-stem sibling directory for {}: {error:#}",
                final_output.display()
            ));
        }
    };
    let partial_output = staging.path().to_path_buf();
    let sample_rate = job.config.timeline.sequence.settings.audio_sample_rate.max(8_000);
    let channel_layout = job.config.timeline.sequence.settings.audio_channel_layout;
    let total_sample_frames =
        match timeline_audio_sample_range(range, sample_rate).and_then(|(_, frames)| {
            u64::try_from(frames)
                .map_err(|_| "audio-stem sample-frame count exceeds u64".to_owned())
        }) {
            Ok(frames) => frames,
            Err(error) => return JobExecutionResult::Failed(error),
        };
    let output_count = prepared_audio.output_count();
    let mut stems = Vec::with_capacity(output_count);
    let mut primary_analysis = None;
    let rendered_stems = match render_audio_stems_to_pcm_f32(
        &job.config.timeline,
        prepared_audio,
        range,
        sample_rate,
        channel_layout,
        audio_owner,
        cancel,
        execution_gate,
        report,
    ) {
        Ok(rendered) => rendered,
        Err(outcome) => return outcome,
    };
    for (index, (output, rendered)) in prepared_audio.outputs().zip(rendered_stems).enumerate() {
        if index == 0 {
            primary_analysis = Some(rendered.loudness);
        }
        let file_name = stem_file_name(index, output.output_id());
        let output_path = stem_path(staging.path(), index, output.output_id());
        let Some(ffmpeg_layout) = ffmpeg_audio_channel_layout(channel_layout) else {
            return JobExecutionResult::Failed(format!(
                "audio-stem layout {channel_layout} has no explicit WAV lowering"
            ));
        };
        let mut command = match mondrian_media::ffmpeg_command() {
            Ok(command) => command,
            Err(error) => return JobExecutionResult::Failed(error.to_string()),
        };
        let resource_policy = execution_gate.resource_policy();
        apply_external_filter_thread_args(&mut command, resource_policy);
        apply_external_codec_thread_args(&mut command, resource_policy);
        command
            .arg("-y")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-f")
            .arg("f32le")
            .arg("-ar")
            .arg(sample_rate.to_string())
            .arg("-channel_layout")
            .arg(ffmpeg_layout)
            .arg("-ac")
            .arg(channel_layout.channel_count().to_string())
            .arg("-i")
            .arg(&rendered.path);
        apply_external_codec_thread_args(&mut command, resource_policy);
        command
            .arg("-map")
            .arg("0:a:0")
            .arg("-c:a")
            .arg("pcm_s24le")
            .arg("-rf64")
            .arg("auto")
            .arg("-f")
            .arg("wav")
            .arg(&output_path);
        let encoded = mondrian_media::run_supervised_command(
            &mut command,
            None,
            SupervisedProcessPolicy {
                stdout: SupervisedStreamCapture::Drain,
                stderr: SupervisedStreamCapture::Tail { limit_bytes: 64 * 1024 },
                ..SupervisedProcessPolicy::default()
            },
            cancel,
        );
        let encoded = match encoded {
            Ok(encoded) => encoded,
            Err(error) if cancel.is_canceled() && !error.has_cleanup_failure() => {
                return JobExecutionResult::Cancelled;
            }
            Err(error) => {
                return JobExecutionResult::Failed(format!(
                    "audio-stem encoder process failed for {}: {error}",
                    output.output_id()
                ));
            }
        };
        if !encoded.status.success() {
            let detail = String::from_utf8_lossy(&encoded.stderr).trim().to_owned();
            return JobExecutionResult::Failed(format!(
                "audio-stem encoder failed for {}: {}",
                output.output_id(),
                if detail.is_empty() {
                    encoded.status.to_string()
                } else {
                    detail
                }
            ));
        }
        stems.push(AudioStemExpectation {
            output_id: output.output_id(),
            name: output.name().to_owned(),
            file_name,
            loudness: rendered.loudness,
        });
    }
    if let Some(audio) = primary_analysis {
        report_diagnostics(ExportJobDiagnostics {
            audio: Some(audio),
            ..ExportJobDiagnostics::default()
        });
    }
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Validating, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::validating(0.95));
    if let Err(error) = validate_and_write_audio_stem_manifest(
        staging.path(),
        AudioStemValidationContract {
            format,
            sample_rate,
            channel_layout,
            sample_frames: total_sample_frames,
            stems,
        },
        cancel,
    ) {
        return if cancel.is_canceled() {
            JobExecutionResult::Cancelled
        } else {
            JobExecutionResult::Failed(format!("audio-stem validation failed: {error}"))
        };
    }
    if let Err(reason) = validate_snapshot_media_revisions(&job.config.timeline) {
        return JobExecutionResult::Failed(reason);
    }
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::publishing(0.995));
    match staging.preserve_source_on_before_namespace_failure().publish_create_new() {
        Ok(evidence) => JobExecutionResult::Published(
            DurableExportPublication::from_directory_storage(evidence),
        ),
        Err(failure) => {
            JobExecutionResult::PublicationFailed(ExportPublicationFailure::from_directory_storage(
                failure,
                final_output,
                Some(partial_output),
            ))
        }
    }
}

fn execute_image_sequence_export(
    job: &RenderJob,
    final_output: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> JobExecutionResult {
    if job.config.output_policy != ExportOutputPolicy::CreateNew {
        return JobExecutionResult::Failed(
            "图像序列当前仅支持 CreateNew 发布；不会递归替换已有目录".to_owned(),
        );
    }
    let mut staging = match OwnedPublicationDirectory::create_sibling(
        final_output,
        &format!("export-{}", job.id()),
    ) {
        Ok(staging) => staging,
        Err(error) => {
            return JobExecutionResult::Failed(format!(
                "failed to reserve an exact sibling image-sequence directory for {}: {error:#}",
                final_output.display()
            ));
        }
    };
    let partial_output = staging.path().to_path_buf();
    let Some(format) = job.config.preset.image_sequence_format() else {
        return JobExecutionResult::Failed(
            "image-sequence execution selected a non-sequence preset".to_owned(),
        );
    };
    let output_pattern = ffmpeg_frame_pattern(staging.path(), format);
    let mut validation_contract = None;
    let outcome = execute_timeline_export(
        job,
        &job.config.timeline,
        TimelineExportOutput::ImageSequence { pattern: &output_pattern, staging: &mut staging },
        &mut validation_contract,
        cancel,
        execution_gate,
        report,
        report_diagnostics,
        audio_owner,
    );
    if !matches!(outcome, JobExecutionResult::ReversibleWorkCompleted) {
        return outcome;
    }
    let Some(ProducedArtifactValidation::ImageSequence { contract, cpu }) = validation_contract
    else {
        return JobExecutionResult::Failed(
            "image-sequence export completed without its validation contract".to_owned(),
        );
    };
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Validating, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::validating(0.99));
    if let Err(error) = validate_and_write_manifest(staging.path(), contract, cancel, &cpu) {
        return if cancel.is_canceled() {
            JobExecutionResult::Cancelled
        } else {
            JobExecutionResult::Failed(format!("图像序列校验失败: {error}"))
        };
    }
    if let Err(reason) = validate_snapshot_media_revisions(&job.config.timeline) {
        return JobExecutionResult::Failed(reason);
    }
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::publishing(0.995));
    match staging.preserve_source_on_before_namespace_failure().publish_create_new() {
        Ok(evidence) => JobExecutionResult::Published(
            DurableExportPublication::from_directory_storage(evidence),
        ),
        Err(failure) => {
            JobExecutionResult::PublicationFailed(ExportPublicationFailure::from_directory_storage(
                failure,
                final_output,
                Some(partial_output),
            ))
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TimelineRenderRange {
    source_start: TimelineTime,
    total_frames: u64,
    fps_num: i64,
    fps_den: i64,
    sequence_frame_rate: Rational,
    frame_sampling: crate::preset::ExportFrameSampling,
}

impl TimelineRenderRange {
    fn time_range(self) -> Result<TimelineTimeRange, String> {
        let frame_count = i64::try_from(self.total_frames)
            .map_err(|_| "export frame count exceeds signed time capacity".to_owned())?;
        let duration = TimelineTime::from_frame_position(FramePosition::new(
            frame_count,
            Rational::new(self.fps_den, self.fps_num),
        ))
        .map_err(|error| error.to_string())?;
        TimelineTimeRange::new(self.source_start, duration).map_err(|error| error.to_string())
    }

    fn evaluation_frame(self, output_index: u64) -> Result<i64, String> {
        let output_index = i64::try_from(output_index)
            .map_err(|_| "export frame index exceeds signed time capacity".to_owned())?;
        let offset = TimelineTime::from_frame_position(FramePosition::new(
            output_index,
            Rational::new(self.fps_den, self.fps_num),
        ))
        .map_err(|error| error.to_string())?;
        let sample_time =
            self.source_start.checked_add(offset).map_err(|error| error.to_string())?;
        match self.frame_sampling {
            crate::preset::ExportFrameSampling::FrameHold => sample_time
                .to_frame_position(self.sequence_frame_rate, FrameRounding::Floor)
                .map(|position| position.frame)
                .map_err(|error| error.to_string()),
        }
    }

    fn interlaced_evaluation_position(
        self,
        output_index: u64,
        second_field: bool,
    ) -> Result<FramePosition, String> {
        if self.sequence_frame_rate != Rational::new(self.fps_num, self.fps_den) {
            return Err(format!(
                "interlaced Program Output requires export cadence {}:{} to match Sequence cadence {}",
                self.fps_num, self.fps_den, self.sequence_frame_rate
            ));
        }
        let output_index = i64::try_from(output_index)
            .map_err(|_| "export frame index exceeds signed time capacity".to_owned())?;
        let field_index = output_index
            .checked_mul(2)
            .and_then(|value| value.checked_add(i64::from(second_field)))
            .ok_or_else(|| "export field index exceeds signed time capacity".to_owned())?;
        let field_rate = Rational::new(
            self.sequence_frame_rate
                .num
                .checked_mul(2)
                .ok_or_else(|| "Sequence field cadence overflowed".to_owned())?,
            self.sequence_frame_rate.den,
        );
        let offset = TimelineTime::from_frame_position(FramePosition::new(
            field_index,
            Rational::new(field_rate.den, field_rate.num),
        ))
        .map_err(|error| error.to_string())?;
        let sample_time =
            self.source_start.checked_add(offset).map_err(|error| error.to_string())?;
        let position = sample_time
            .to_frame_position(field_rate, FrameRounding::Floor)
            .map_err(|error| error.to_string())?;
        if TimelineTime::from_frame_position(position).map_err(|error| error.to_string())?
            != sample_time
        {
            return Err(format!(
                "interlaced export sample time {sample_time} is not exactly representable on the Sequence field grid"
            ));
        }
        Ok(position)
    }
}

enum TimelineAudioInput {
    PcmFile {
        path: PathBuf,
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
        analysis: AudioLoudnessReport,
    },
    Silent {
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
        analysis: AudioLoudnessReport,
    },
    Disabled,
}

impl TimelineAudioInput {
    const fn analysis(&self) -> Option<AudioLoudnessReport> {
        match self {
            Self::PcmFile { analysis, .. } | Self::Silent { analysis, .. } => Some(*analysis),
            Self::Disabled => None,
        }
    }
}

#[derive(Debug, Clone)]
struct DecodedVideoLayer {
    pixels: DecodedVideoLayerPixels,
    source_resolution: Resolution,
    picture_geometry: ResolvedPictureGeometry,
    source_fingerprint: MediaFileFingerprint,
    video_stream_index: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    decode_diagnostics: Option<PreviewDecodeDiagnostics>,
    stage_diagnostics: RenderColorStageDiagnostics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ExportDecodedSourceRoute {
    CpuWorking,
    GpuInput,
}

#[derive(Debug, Clone)]
enum DecodedVideoLayerPixels {
    CpuWorking {
        frame: CpuColorFrame,
        is_data_texture: bool,
    },
    GpuInput(PreparedSourceFrame),
    GpuNative {
        frame: Arc<mondrian_media::PreviewNativeDecodedFrame>,
        source_color_space: ColorSpace,
        transform: mondrian_renderer::RenderInputTransform,
    },
    GpuYuv {
        frame: Arc<mondrian_media::CpuYuvFrame>,
        transform: mondrian_renderer::RenderInputTransform,
    },
}

impl DecodedVideoLayer {
    fn image_sampling(&self) -> Option<mondrian_core::ImageSampling> {
        match &self.pixels {
            DecodedVideoLayerPixels::CpuWorking { frame, .. } => Some(frame.rgba_f32().sampling),
            DecodedVideoLayerPixels::GpuInput(source) => Some(source.sampling()),
            DecodedVideoLayerPixels::GpuNative { .. } | DecodedVideoLayerPixels::GpuYuv { .. } => {
                self.picture_geometry.image_sampling(self.extent()).ok()
            }
        }
    }

    fn route(&self) -> ExportDecodedSourceRoute {
        match self.pixels {
            DecodedVideoLayerPixels::CpuWorking { .. } => ExportDecodedSourceRoute::CpuWorking,
            DecodedVideoLayerPixels::GpuInput(_)
            | DecodedVideoLayerPixels::GpuYuv { .. }
            | DecodedVideoLayerPixels::GpuNative { .. } => ExportDecodedSourceRoute::GpuInput,
        }
    }

    fn extent(&self) -> Resolution {
        match &self.pixels {
            DecodedVideoLayerPixels::CpuWorking { frame, .. } => decoded_frame_resolution(frame),
            DecodedVideoLayerPixels::GpuNative { frame, .. } => {
                Resolution { width: frame.width, height: frame.height }
            }
            DecodedVideoLayerPixels::GpuYuv { frame, .. } => {
                Resolution { width: frame.width, height: frame.height }
            }
            DecodedVideoLayerPixels::GpuInput(source) => {
                let (width, height) = source.extent();
                Resolution { width, height }
            }
        }
    }

    fn cpu_frame(&self) -> Result<&CpuColorFrame, String> {
        match &self.pixels {
            DecodedVideoLayerPixels::CpuWorking { frame, .. } => Ok(frame),
            DecodedVideoLayerPixels::GpuInput(_)
            | DecodedVideoLayerPixels::GpuYuv { .. }
            | DecodedVideoLayerPixels::GpuNative { .. } => {
                Err("GPU input source reached the CPU Export visual route".to_owned())
            }
        }
    }

    fn gpu_source(&self) -> Result<GpuVisualFrameSource, String> {
        match &self.pixels {
            DecodedVideoLayerPixels::CpuWorking { frame, is_data_texture } => {
                Ok(export_gpu_cpu_source(frame, *is_data_texture))
            }
            DecodedVideoLayerPixels::GpuNative { frame, source_color_space, transform } => {
                Ok(GpuVisualFrameSource::Native {
                    frame: Arc::clone(frame),
                    source_color_space: *source_color_space,
                    transform: transform.clone(),
                })
            }
            DecodedVideoLayerPixels::GpuYuv { frame, transform } => {
                Ok(GpuVisualFrameSource::CompactYuv {
                    frame: Arc::clone(frame),
                    transform: transform.clone(),
                })
            }
            DecodedVideoLayerPixels::GpuInput(source) => {
                if let Some((source, transform)) = source.color_managed_gpu_input() {
                    Ok(GpuVisualFrameSource::ColorManaged { source, transform })
                } else if let Some(frame) = source.data_texture_frame() {
                    Ok(GpuVisualFrameSource::DataTexture(Arc::new(frame)))
                } else {
                    Err("prepared GPU Export source has no typed input route".to_owned())
                }
            }
        }
    }
}

enum TimelineExportOutput<'a> {
    MediaFile(&'a Path),
    ImageSequence {
        pattern: &'a Path,
        staging: &'a mut OwnedPublicationDirectory,
    },
}

fn timeline_artifact_validation(
    job: &RenderJob,
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
    range: &TimelineRenderRange,
    audio_input: &TimelineAudioInput,
    visual_session: &ExportVisualRenderSession,
) -> Result<ProducedArtifactValidation, JobExecutionResult> {
    let (width, height) = (delivery.resolution.width, delivery.resolution.height);
    let mut expected_video_signal =
        match expected_export_video_signal(&timeline.sequence.settings, delivery) {
            Ok(signal) => signal,
            Err(error) => return Err(JobExecutionResult::Failed(error)),
        };
    if let ResolvedExportArtifactEncoding::MediaFile { video, .. } = &delivery.artifact
        && crate::mezzanine::professional_mezzanine_contract(video).is_some()
    {
        // Qualified progressive DNxHR and raw MOV/MXF streams may omit a
        // stream-level field_order; decoded-frame evidence proves that row.
        // Interlaced v210 must retain both the explicit `tt` tag and the
        // decoded-frame dominance contract.
        if delivery.field_order == mondrian_core::timeline_data::FieldOrder::Progressive {
            expected_video_signal.field_order = None;
        }
        if !crate::mezzanine::requires_stream_range_tag(video) {
            expected_video_signal.color_range = None;
        }
    }
    let validation_contract = match &delivery.artifact {
        ResolvedExportArtifactEncoding::MediaFile { container, video, audio } => {
            let expected_audio = match audio_input {
                TimelineAudioInput::Disabled => None,
                TimelineAudioInput::PcmFile { sample_rate, channel_layout, .. }
                | TimelineAudioInput::Silent { sample_rate, channel_layout, .. } => {
                    match expected_audio_constraints(audio, *sample_rate, *channel_layout) {
                        Some(expected) => Some(expected),
                        None => {
                            return Err(JobExecutionResult::Failed(
                                "已启用的音频输出没有可证明的编码合同".to_string(),
                            ));
                        }
                    }
                }
            };
            ProducedArtifactValidation::MediaFile(Box::new(ExportValidationExpectations {
                container: *container,
                video: ExpectedStream::Required(ExpectedVideoConstraints {
                    encoding: Some(expected_video_encoding(video)),
                    codec_tag: (*container == Container::Mov)
                        .then(|| crate::mezzanine::expected_mov_codec_tag(video))
                        .flatten()
                        .map(str::to_owned),
                    bit_depth: Some(delivery_bit_depth_value(delivery.bit_depth)),
                    width: Some(width),
                    height: Some(height),
                    fps_num: Some(range.fps_num),
                    fps_den: Some(range.fps_den),
                    signal: Some(expected_video_signal),
                    coding: Some(delivery.video_coding),
                    require_progressive_frame: delivery.field_order
                        == mondrian_core::timeline_data::FieldOrder::Progressive,
                    require_interlaced_top_field_first: match delivery.field_order {
                        mondrian_core::timeline_data::FieldOrder::Progressive => None,
                        mondrian_core::timeline_data::FieldOrder::UpperFirst => Some(true),
                        mondrian_core::timeline_data::FieldOrder::LowerFirst => Some(false),
                    },
                }),
                audio: expected_audio
                    .map(ExpectedStream::Required)
                    .unwrap_or(ExpectedStream::Forbidden),
                expected_duration_secs: Some(
                    range.total_frames as f64 * range.fps_den as f64 / range.fps_num.max(1) as f64,
                ),
            }))
        }
        ResolvedExportArtifactEncoding::ImageSequence { format } => {
            ProducedArtifactValidation::ImageSequence {
                contract: ImageSequenceValidationContract {
                    format: *format,
                    frame_count: range.total_frames,
                    width,
                    height,
                    frame_rate: delivery.frame_rate,
                    sample_aspect_ratio: delivery.sample_aspect_ratio,
                    color_space: delivery.color_target.color_space,
                    alpha_mode: job.config.preset.alpha_mode,
                },
                cpu: visual_session.composite_scratch.cpu_visual_execution_lease(),
            }
        }
        ResolvedExportArtifactEncoding::AudioStems { .. } => {
            return Err(JobExecutionResult::Failed(
                "audio-stem package entered the visual export executor".to_owned(),
            ));
        }
        ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => {
            return Err(JobExecutionResult::Failed(
                "professional delivery entered the generic visual export executor".to_owned(),
            ));
        }
    };
    Ok(validation_contract)
}

fn execute_timeline_export(
    job: &RenderJob,
    timeline: &TimelineExportSnapshot,
    output: TimelineExportOutput<'_>,
    validation_contract_out: &mut Option<ProducedArtifactValidation>,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> JobExecutionResult {
    let (output_path, image_staging) = match output {
        TimelineExportOutput::MediaFile(path) => (path, None),
        TimelineExportOutput::ImageSequence { pattern, staging } => (pattern, Some(staging)),
    };
    let mut temp_audio_path_to_cleanup: Option<PathBuf> = None;
    let result = (|| {
        if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
            return JobExecutionResult::Cancelled;
        }
        let resource_policy = execution_gate.resource_policy();

        if let Err(reason) = validate_snapshot_media_revisions(timeline) {
            return JobExecutionResult::Failed(reason);
        }
        let delivery = match crate::delivery::resolve_export_delivery(
            &job.config.preset,
            &timeline.sequence.settings,
            &timeline.color_environment,
        ) {
            Ok(delivery) => delivery,
            Err(error) => return JobExecutionResult::Failed(error.to_string()),
        };
        let range = match compute_timeline_render_range_for_delivery(timeline, &delivery) {
            Ok(range) => range,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        if range.total_frames == 0 {
            return JobExecutionResult::Failed("时间线导出范围为空".to_string());
        }
        let selected_time_range = match range.time_range() {
            Ok(range) => range,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        let dynamic_hdr_delivery = match crate::dynamic_hdr::resolve_dynamic_hdr_delivery(
            timeline,
            &delivery,
            selected_time_range,
        ) {
            Ok(delivery) => delivery,
            Err(error) => return JobExecutionResult::Failed(error),
        };

        let Some(prepared_visual) =
            timeline.prepared_execution().map(|execution| execution.visual())
        else {
            return JobExecutionResult::Failed(
                "immutable export visual execution snapshot was not admitted".to_owned(),
            );
        };
        let mut visual_session = match ExportVisualRenderSession::for_execution_generation(
            execution_gate.attempt_generation(),
            resource_policy,
            prepared_visual,
        ) {
            Ok(session) => session,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        let export_color_context = match resolved_export_color_context(timeline, &delivery) {
            Ok(context) => context,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        let resident_delivery = if job.config.broadcast_qc.is_some() {
            Err(ExportResidentEncodeBlocker::BroadcastQcObservationRequired)
        } else {
            qualify_resident_video_export(
                timeline,
                &delivery,
                job.config.preset.alpha_mode,
                resource_policy,
            )
        };
        let resident_visual_range = match preflight_timeline_visual_range_at_resolution(
            timeline,
            range,
            delivery.field_order,
            Resolution {
                width: delivery.resolution.width,
                height: delivery.resolution.height,
            },
            export_color_context,
            resident_delivery.is_ok(),
            cancel,
            || execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel),
            &mut visual_session,
        ) {
            Ok(supports_resident) => supports_resident,
            Err(outcome) => return outcome,
        };
        let media_diagnostics = match export_media_diagnostic_set(timeline) {
            Ok(diagnostics) => diagnostics,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        if let Err(error) =
            validate_timeline_dynamic_hdr_delivery(timeline, media_diagnostics.issue_summary)
        {
            return JobExecutionResult::Failed(error);
        }

        let audio_codec = match &delivery.artifact {
            ResolvedExportArtifactEncoding::MediaFile { audio, .. } => audio,
            ResolvedExportArtifactEncoding::ImageSequence { .. }
            | ResolvedExportArtifactEncoding::AudioStems { .. }
            | ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => {
                &AudioCodecConfig::Disabled
            }
        };
        let audio_input = prepare_timeline_audio_input(
            audio_codec,
            timeline,
            range,
            cancel,
            execution_gate,
            report,
            audio_owner,
        );
        let audio_input = match audio_input {
            Ok(input) => input,
            Err(outcome) => return outcome,
        };
        let audio_analysis = audio_input.analysis();
        if let TimelineAudioInput::PcmFile { path, .. } = &audio_input {
            temp_audio_path_to_cleanup = Some(path.clone());
        }

        let (width, height) = (delivery.resolution.width, delivery.resolution.height);
        let validation_contract = match timeline_artifact_validation(
            job,
            timeline,
            &delivery,
            &range,
            &audio_input,
            &visual_session,
        ) {
            Ok(contract) => contract,
            Err(error) => return error,
        };

        let ordered_effects = visual_session.composite_scratch.has_sequential_render();
        match crate::dynamic_hdr::execute_dynamic_hdr_delivery(
            &dynamic_hdr_delivery,
            &job.config,
            timeline,
            &delivery,
            selected_time_range,
            range.total_frames,
            output_path,
            cancel,
        ) {
            Ok(Some(evidence)) => {
                if let Err(error) = visual_session.composite_scratch.finish_sequential_render() {
                    return JobExecutionResult::Failed(error.to_string());
                }
                if job.config.broadcast_qc.is_some() {
                    return JobExecutionResult::Failed(
                        "broadcast QC requires decoded delivery-picture observation; byte-preserved Dynamic HDR export cannot bypass analysis"
                            .to_owned(),
                    );
                }
                report_diagnostics(ExportJobDiagnostics {
                    audio: audio_analysis,
                    dynamic_hdr_preservation: Some(evidence),
                    ..ExportJobDiagnostics::default()
                });
                *validation_contract_out = Some(validation_contract);
                return JobExecutionResult::ReversibleWorkCompleted;
            }
            Ok(None) => {}
            Err(error) => return JobExecutionResult::Failed(error),
        }
        if !ordered_effects {
            match try_execute_smart_render(
                job,
                timeline,
                &delivery,
                range,
                &audio_input,
                &validation_contract,
                output_path,
                cancel,
                execution_gate,
                report,
            ) {
                Ok(Some(evidence)) => {
                    report_diagnostics(ExportJobDiagnostics {
                        audio: audio_analysis,
                        smart_render: Some(evidence),
                        ..ExportJobDiagnostics::default()
                    });
                    *validation_contract_out = Some(validation_contract);
                    return JobExecutionResult::ReversibleWorkCompleted;
                }
                Ok(None) => {}
                Err(outcome) => return outcome,
            }
        }
        visual_session.visual_diagnostics.resident_encode_admission_attempts = visual_session
            .visual_diagnostics
            .resident_encode_admission_attempts
            .saturating_add(1);
        let resident_qualification = resident_delivery.and_then(|plan| {
            if ordered_effects {
                Err(ExportResidentEncodeBlocker::SequentialCpuEffects)
            } else if !resident_visual_range {
                Err(ExportResidentEncodeBlocker::VisualClosureUnsupported)
            } else {
                Ok(plan)
            }
        });
        match resident_qualification {
            Ok(plan) => {
                #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
                match execute_resident_video_export(
                    timeline,
                    &delivery,
                    range,
                    &audio_input,
                    output_path,
                    cancel,
                    execution_gate,
                    report,
                    report_diagnostics,
                    &mut visual_session,
                    ExportRenderInitialDiagnostics {
                        asset_issue_summary: media_diagnostics.issue_summary,
                        audio_analysis,
                    },
                    plan,
                ) {
                    ResidentExportAttemptOutcome::Completed => {
                        *validation_contract_out = Some(validation_contract);
                        return JobExecutionResult::ReversibleWorkCompleted;
                    }
                    ResidentExportAttemptOutcome::NotStarted(reason) => {
                        tracing::debug!(%reason, "resident video route did not start");
                        visual_session.visual_diagnostics.resident_encode_blocker =
                            Some(ExportResidentEncodeBlocker::BackendUnavailable);
                    }
                    ResidentExportAttemptOutcome::Cancelled => {
                        return JobExecutionResult::Cancelled;
                    }
                    ResidentExportAttemptOutcome::Failed(reason) => {
                        return JobExecutionResult::Failed(reason);
                    }
                }
                #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
                {
                    let _ = plan;
                    visual_session.visual_diagnostics.resident_encode_blocker =
                        Some(ExportResidentEncodeBlocker::BackendUnavailable);
                }
            }
            Err(blocker) => {
                visual_session.visual_diagnostics.resident_encode_blocker = Some(blocker);
            }
        }
        let resolved_video_encoder = match &delivery.artifact {
            ResolvedExportArtifactEncoding::MediaFile { .. } => {
                let adapter = visual_session.active_adapter_identity();
                match crate::hardware_encoding::resolve_video_encoder(
                    &delivery,
                    adapter.as_ref(),
                    timeline
                        .sequence
                        .settings
                        .delivery
                        .static_hdr_metadata_policy
                        .writes_authored_metadata(),
                    cancel,
                ) {
                    Ok(selection) => {
                        visual_session.visual_diagnostics.video_encoder =
                            Some(selection.diagnostics);
                        Some(selection.encoder)
                    }
                    Err(mondrian_core::MondrianError::Cancelled) => {
                        return JobExecutionResult::Cancelled;
                    }
                    Err(error) => return JobExecutionResult::Failed(error.to_string()),
                }
            }
            ResolvedExportArtifactEncoding::ImageSequence { .. } => None,
            ResolvedExportArtifactEncoding::AudioStems { .. } => {
                return JobExecutionResult::Failed(
                    "audio-stem package entered video encoder resolution".to_owned(),
                );
            }
            ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => {
                return JobExecutionResult::Failed(
                    "professional delivery entered generic video encoder resolution".to_owned(),
                );
            }
        };
        let image_encoding = match delivery.artifact {
            ResolvedExportArtifactEncoding::ImageSequence { format } => {
                match resolve_image_sequence_encoding(format, job.config.preset.alpha_mode) {
                    Ok(contract) => Some((format, contract)),
                    Err(error) => return JobExecutionResult::Failed(error.to_owned()),
                }
            }
            ResolvedExportArtifactEncoding::MediaFile { .. }
            | ResolvedExportArtifactEncoding::AudioStems { .. }
            | ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => None,
        };
        if let Some((_, image_contract)) = image_encoding
            && image_contract.adapter == ImageSequenceEncoderAdapter::NativeFrame
            && let ProducedArtifactValidation::ImageSequence { contract: image_validation, .. } =
                &validation_contract
        {
            let Some(staging) = image_staging else {
                return JobExecutionResult::Failed(
                    "native image sequence requires an owned staging directory".to_owned(),
                );
            };
            let outcome = write_native_image_sequence_frames(
                staging,
                *image_validation,
                timeline,
                range,
                &delivery,
                cancel,
                execution_gate,
                report,
                report_diagnostics,
                visual_session,
                ExportRenderObservations {
                    broadcast_qc_profile: job.config.broadcast_qc.as_ref(),
                    initial_diagnostics: ExportRenderInitialDiagnostics {
                        asset_issue_summary: media_diagnostics.issue_summary,
                        audio_analysis,
                    },
                },
            );
            if matches!(outcome, JobExecutionResult::ReversibleWorkCompleted) {
                *validation_contract_out = Some(validation_contract);
            }
            return outcome;
        }
        let mut cmd = match mondrian_media::ffmpeg_command() {
            Ok(command) => command,
            Err(error) => return JobExecutionResult::Failed(error.to_string()),
        };
        let frame_contract = export_frame_contract(&delivery);
        let pix_fmt = frame_contract.ffmpeg_pix_fmt();
        cmd.arg("-y").arg("-hide_banner").arg("-loglevel").arg("error");
        apply_external_filter_thread_args(&mut cmd, resource_policy);
        apply_external_codec_thread_args(&mut cmd, resource_policy);
        cmd.arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg(pix_fmt)
            .arg("-s")
            .arg(format!("{width}x{height}"))
            .arg("-r")
            .arg(format!("{}/{}", range.fps_num, range.fps_den))
            .arg("-i")
            .arg("pipe:0");

        // Both inputs are bounded by the same timeline range. Let each finish:
        // codec delay and audio packet rounding must not truncate video cadence.
        match &audio_input {
            TimelineAudioInput::PcmFile { path, sample_rate, channel_layout, .. } => {
                let Some(ffmpeg_layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                    return JobExecutionResult::Failed(format!(
                        "audio output layout {channel_layout:?} has no explicit FFmpeg lowering"
                    ));
                };
                apply_external_codec_thread_args(&mut cmd, resource_policy);
                cmd.arg("-f")
                    .arg("f32le")
                    .arg("-ar")
                    .arg(sample_rate.to_string())
                    .arg("-channel_layout")
                    .arg(ffmpeg_layout)
                    .arg("-ac")
                    .arg(channel_layout.channel_count().to_string())
                    .arg("-i")
                    .arg(path)
                    .arg("-map")
                    .arg("0:v:0")
                    .arg("-map")
                    .arg("1:a:0");
            }
            TimelineAudioInput::Silent { sample_rate, channel_layout, analysis } => {
                let Some(channel_layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                    return JobExecutionResult::Failed(format!(
                        "audio output layout {channel_layout:?} has no explicit FFmpeg lowering"
                    ));
                };
                apply_external_codec_thread_args(&mut cmd, resource_policy);
                cmd.arg("-f")
                    .arg("lavfi")
                    .arg("-i")
                    .arg(format!(
                        "anullsrc=channel_layout={channel_layout}:sample_rate={sample_rate},atrim=end_sample={}",
                        analysis.sample_frames
                    ))
                    .arg("-map")
                    .arg("0:v:0")
                    .arg("-map")
                    .arg("1:a:0");
            }
            TimelineAudioInput::Disabled => {
                cmd.arg("-an");
            }
        }

        apply_external_codec_thread_args(&mut cmd, resource_policy);
        match &delivery.artifact {
            ResolvedExportArtifactEncoding::MediaFile { container, video, audio } => {
                let Some(encoder) = resolved_video_encoder else {
                    return JobExecutionResult::Failed(
                        "media-file export has no resolved video encoder".to_owned(),
                    );
                };
                apply_video_codec_args(&mut cmd, video, delivery.video_coding, encoder);
                apply_export_video_signal_args(&mut cmd, &timeline.sequence.settings, &delivery);
                if let Err(err) = apply_encoder_signal_params(
                    &mut cmd,
                    video,
                    encoder,
                    &timeline.sequence.settings,
                    &delivery,
                ) {
                    return JobExecutionResult::Failed(err);
                }
                if !matches!(&audio_input, TimelineAudioInput::Disabled) {
                    apply_audio_codec_args(&mut cmd, audio);
                }
                cmd.arg("-f").arg(container_format(container)).arg(output_path);
            }
            ResolvedExportArtifactEncoding::ImageSequence { format } => {
                apply_export_video_signal_args(&mut cmd, &timeline.sequence.settings, &delivery);
                let Some((_, image_contract)) = image_encoding else {
                    return JobExecutionResult::Failed(
                        "image-sequence encoder lost its resolved contract".to_owned(),
                    );
                };
                if let Err(error) = apply_ffmpeg_image_encoder_args(
                    &mut cmd,
                    *format,
                    image_contract.output_pixel_format,
                ) {
                    return JobExecutionResult::Failed(error.to_owned());
                }
                cmd.arg("-start_number")
                    .arg("0")
                    .arg("-frames:v")
                    .arg(range.total_frames.to_string())
                    .arg("-f")
                    .arg("image2")
                    .arg(output_path);
            }
            ResolvedExportArtifactEncoding::AudioStems { .. } => {
                return JobExecutionResult::Failed(
                    "audio-stem package entered FFmpeg video command construction".to_owned(),
                );
            }
            ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => {
                return JobExecutionResult::Failed(
                    "professional delivery entered generic FFmpeg command construction".to_owned(),
                );
            }
        }

        if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
            return JobExecutionResult::Cancelled;
        }
        let process_policy = SupervisedProcessPolicy {
            pipe_stdin: true,
            stdout: SupervisedStreamCapture::Drain,
            stderr: SupervisedStreamCapture::Tail { limit_bytes: 64 * 1024 },
            deadline: None,
            ..SupervisedProcessPolicy::default()
        };
        let mut child = match SupervisedChild::spawn(&mut cmd, process_policy) {
            Ok(child) => child,
            Err(err) => {
                return process_supervision_failure("启动 ffmpeg", err);
            }
        };

        match write_timeline_frames(
            &mut child,
            timeline,
            range,
            width,
            height,
            job.config.preset.alpha_mode,
            &delivery,
            cancel,
            execution_gate,
            report,
            report_diagnostics,
            &mut visual_session,
            ExportRenderObservations {
                broadcast_qc_profile: job.config.broadcast_qc.as_ref(),
                initial_diagnostics: ExportRenderInitialDiagnostics {
                    asset_issue_summary: media_diagnostics.issue_summary,
                    audio_analysis,
                },
            },
        ) {
            JobExecutionResult::ReversibleWorkCompleted => {}
            JobExecutionResult::Published(_) | JobExecutionResult::PublicationFailed(_) => {
                return JobExecutionResult::Failed(
                    "frame writer crossed publication authority inside reversible export work"
                        .to_owned(),
                );
            }
            JobExecutionResult::Cancelled => {
                return JobExecutionResult::Cancelled;
            }
            JobExecutionResult::Failed(reason) => {
                return JobExecutionResult::Failed(reason);
            }
        }

        if !execution_gate.wait_at_boundary(ExportProgressPhase::Encoding, cancel) {
            return JobExecutionResult::Cancelled;
        }

        report(ExportProgress::encoding(0.98));
        match child.finish(cancel) {
            Ok(output) if output.status.success() => {
                *validation_contract_out = Some(validation_contract);
                JobExecutionResult::ReversibleWorkCompleted
            }
            Ok(output) => {
                let stderr_tail = String::from_utf8_lossy(&output.stderr);
                let reason = stderr_tail
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .map(|line| line.trim().to_string())
                    .unwrap_or_else(|| format!("ffmpeg 退出码：{}", output.status));
                JobExecutionResult::Failed(format!("时间线编码失败：{reason}"))
            }
            Err(error) => process_supervision_failure("等待 ffmpeg 编码完成", error),
        }
    })();

    if let Some(path) = temp_audio_path_to_cleanup {
        let _ = std::fs::remove_file(path);
    }
    result
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[derive(Debug)]
enum ResidentExportAttemptOutcome {
    Completed,
    NotStarted(String),
    Cancelled,
    Failed(String),
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn execute_resident_video_export(
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
    range: TimelineRenderRange,
    audio_input: &TimelineAudioInput,
    output_path: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    visual_session: &mut ExportVisualRenderSession,
    initial_diagnostics: ExportRenderInitialDiagnostics,
    plan: ResidentVideoExportPlan,
) -> ResidentExportAttemptOutcome {
    let renderer_adapter_identity = visual_session.active_adapter_identity();
    let width = delivery.resolution.width;
    let height = delivery.resolution.height;
    let frame_rate_num = match u32::try_from(delivery.frame_rate.num) {
        Ok(value) if value > 0 => value,
        _ => {
            return ResidentExportAttemptOutcome::NotStarted(
                "resident video frame-rate numerator is invalid".to_owned(),
            );
        }
    };
    let frame_rate_den = match u32::try_from(delivery.frame_rate.den) {
        Ok(value) if value > 0 => value,
        _ => {
            return ResidentExportAttemptOutcome::NotStarted(
                "resident video frame-rate denominator is invalid".to_owned(),
            );
        }
    };
    let adapter_contract = mondrian_renderer::ResidentEncodeAdapterContract {
        width,
        height,
        frame_rate_num,
        frame_rate_den,
        bit_depth: plan.bit_depth,
        colorimetry: plan.colorimetry,
        full_range: plan.full_range,
        chroma_location: mondrian_media::ResidentEncodeChromaLocation::Left,
        max_frames_in_flight: usize::try_from(plan.surface_pool_size).unwrap_or(usize::MAX),
    };
    let mut adapter =
        match visual_session.gpu_output.create_resident_encode_adapter(adapter_contract) {
            Ok(adapter) => adapter,
            Err(error) => {
                tracing::debug!(%error, "resident video Adapter qualification rejected");
                return ResidentExportAttemptOutcome::NotStarted(error.to_string());
            }
        };
    #[cfg(target_os = "macos")]
    {
        visual_session.visual_diagnostics.resident_encode_transport_allocation_bytes =
            adapter.diagnostics().bridge_allocation_bytes;
    }
    let temp_dir = match tempfile::Builder::new().prefix("mondrian-resident-video-").tempdir() {
        Ok(directory) => directory,
        Err(error) => {
            tracing::debug!(%error, "resident video temporary directory unavailable");
            return ResidentExportAttemptOutcome::NotStarted(error.to_string());
        }
    };
    // D3D12VA emits HEVC parameter sets with its first packet rather than as
    // codec extradata during open. MPEG-TS admits that standard Annex-B stream
    // while preserving timestamps for the final pixel-free stream-copy mux.
    let resident_video_path = temp_dir.path().join("resident-video.ts");
    let config = ResidentVideoEncoderConfig {
        codec: plan.codec,
        output_path: resident_video_path.clone(),
        width,
        height,
        frame_rate_num,
        frame_rate_den,
        sample_aspect_ratio_num: delivery.sample_aspect_ratio.numerator(),
        sample_aspect_ratio_den: delivery.sample_aspect_ratio.denominator(),
        bit_depth: plan.bit_depth,
        colorimetry: plan.colorimetry,
        full_range: plan.full_range,
        chroma_location: mondrian_media::ResidentEncodeChromaLocation::Left,
        keyframe_interval_frames: plan.keyframe_interval_frames,
        max_b_frames: plan.max_b_frames,
        quantizer: plan.quantizer,
        surface_pool_size: plan.surface_pool_size,
    };
    #[cfg(target_os = "windows")]
    let encoder_open =
        D3D12ResidentHevcEncoderSession::open(&adapter.encoder_device_root(), config);
    #[cfg(target_os = "linux")]
    let encoder_open = CudaResidentHevcEncoderSession::open(&adapter.encoder_device_root(), config);
    #[cfg(target_os = "macos")]
    let encoder_open =
        VideoToolboxResidentVideoEncoderSession::open(&adapter.encoder_device_root(), config);
    let mut encoder = match encoder_open {
        Ok(encoder) => encoder,
        Err(error) => {
            tracing::debug!(%error, "resident video encoder Session rejected");
            return ResidentExportAttemptOutcome::NotStarted(error.to_string());
        }
    };
    let mut diagnostics = ExportJobDiagnostics::default();
    diagnostics
        .color
        .record_asset_issue_summary(initial_diagnostics.asset_issue_summary);
    diagnostics.audio = initial_diagnostics.audio_analysis;
    let outcome = (|| {
        #[cfg(target_os = "windows")]
        let encoder_diagnostics = crate::hardware_encoding::resident_hevc_d3d12_diagnostics(
            renderer_adapter_identity.as_ref(),
        );
        #[cfg(target_os = "linux")]
        let encoder_diagnostics = crate::hardware_encoding::resident_hevc_cuda_diagnostics(
            renderer_adapter_identity.as_ref(),
        );
        #[cfg(target_os = "macos")]
        let encoder_diagnostics = crate::hardware_encoding::resident_videotoolbox_diagnostics(
            plan.codec,
            renderer_adapter_identity.as_ref(),
            false,
        );
        visual_session.visual_diagnostics.video_encoder = Some(encoder_diagnostics);
        visual_session.visual_diagnostics.resident_encode_sessions =
            visual_session.visual_diagnostics.resident_encode_sessions.saturating_add(1);
        let root_color_context = match resolved_export_color_context(timeline, delivery) {
            Ok(context) => context,
            Err(error) => return ResidentExportAttemptOutcome::Failed(error),
        };
        let delivery_pixels = ExportDeliveryPixelContract::from_delivery(delivery);
        let total = range.total_frames.max(1);
        let mut submitted = 0_u64;

        for index in 0..total {
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Rendering, cancel) {
                return ResidentExportAttemptOutcome::Cancelled;
            }
            let timeline_frame = match range.evaluation_frame(index) {
                Ok(frame) => frame,
                Err(error) => return ResidentExportAttemptOutcome::Failed(error),
            };
            let mut frame_color_counts = InputColorResolutionSourceCounts::default();
            let mut frame_stage_diagnostics = RenderColorStageDiagnostics::default();
            let mut frame_composite_diagnostics = TimelineCompositeDiagnostics::default();
            let source = match render_timeline_frame_resident_with_session_cancellable(
                timeline,
                timeline_frame,
                width,
                height,
                ExportAlphaMode::FlattenBlack,
                root_color_context.clone(),
                delivery_pixels,
                Some(&mut frame_color_counts),
                Some(&mut frame_stage_diagnostics),
                Some(&mut frame_composite_diagnostics),
                Some(&mut diagnostics.color),
                visual_session,
                cancel,
            ) {
                Ok(source) => source,
                Err(_error) if cancel.is_canceled() => {
                    return ResidentExportAttemptOutcome::Cancelled;
                }
                Err(error) => {
                    return ResidentExportAttemptOutcome::Failed(format!(
                        "resident video render failed after {submitted} submitted frames: {error}"
                    ));
                }
            };
            let destination = match encoder.acquire_input_frame() {
                Ok(frame) => frame,
                Err(error) => {
                    return ResidentExportAttemptOutcome::Failed(format!(
                    "resident video surface acquisition failed after {submitted} frames: {error}"
                ));
                }
            };
            let ready = match adapter.process(source, destination) {
                Ok(ready) => ready,
                Err(error) => {
                    return ResidentExportAttemptOutcome::Failed(format!(
                        "resident video native conversion failed after {submitted} frames: {error}"
                    ));
                }
            };
            if let Err(error) = encoder.submit_input_frame(ready, index) {
                return ResidentExportAttemptOutcome::Failed(format!(
                    "resident video encoder rejected frame {index}: {error}"
                ));
            }
            submitted = submitted.saturating_add(1);
            diagnostics.color.record_frame_diagnostics(
                frame_color_counts,
                frame_stage_diagnostics,
                frame_composite_diagnostics,
            );
            visual_session.visual_diagnostics.resident_encode_frames = submitted;
            #[cfg(target_os = "windows")]
            {
                visual_session.visual_diagnostics.resident_encode_video_process_submissions =
                    adapter.diagnostics().video_process_submissions;
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                visual_session.visual_diagnostics.resident_encode_video_process_submissions =
                    adapter.diagnostics().color_conversion_submissions;
            }
            #[cfg(target_os = "macos")]
            {
                visual_session.visual_diagnostics.video_encoder =
                    Some(crate::hardware_encoding::resident_videotoolbox_diagnostics(
                        plan.codec,
                        renderer_adapter_identity.as_ref(),
                        encoder.diagnostics().hardware_observed,
                    ));
            }
            diagnostics.visual = visual_session.visual_diagnostics();
            report_diagnostics(diagnostics.clone());
            let ratio = submitted as f32 / total as f32;
            report(ExportProgress::rendering(
                (0.18 + 0.72 * ratio).clamp(0.18, 0.92),
                submitted,
                total,
            ));
        }

        if cancel.is_canceled() {
            return ResidentExportAttemptOutcome::Cancelled;
        }
        if let Err(error) = encoder.finish() {
            return ResidentExportAttemptOutcome::Failed(format!(
                "resident video encoder finalization failed: {error}"
            ));
        }
        #[cfg(target_os = "macos")]
        let media_evidence = encoder.diagnostics();
        #[cfg(target_os = "macos")]
        if !media_evidence.hardware_observed || !media_evidence.consuming_shutdown {
            return ResidentExportAttemptOutcome::Failed(
                "resident VideoToolbox hardware/consuming shutdown proof missing".to_owned(),
            );
        }

        if !execution_gate.wait_at_boundary(ExportProgressPhase::Encoding, cancel) {
            return ResidentExportAttemptOutcome::Cancelled;
        }
        let ResolvedExportArtifactEncoding::MediaFile { container, audio, .. } = &delivery.artifact
        else {
            return ResidentExportAttemptOutcome::Failed(
                "resident video route lost its media-file contract".to_owned(),
            );
        };
        let mut command = match mondrian_media::ffmpeg_command() {
            Ok(command) => command,
            Err(error) => return ResidentExportAttemptOutcome::Failed(error.to_string()),
        };
        let resource_policy = execution_gate.resource_policy();
        apply_external_filter_thread_args(&mut command, resource_policy);
        apply_external_codec_thread_args(&mut command, resource_policy);
        command
            .arg("-y")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-f")
            .arg("mpegts")
            .arg("-i")
            .arg(&resident_video_path);
        match audio_input {
            TimelineAudioInput::PcmFile { path, sample_rate, channel_layout, .. } => {
                let Some(layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                    return ResidentExportAttemptOutcome::Failed(
                        "resident video audio layout has no FFmpeg lowering".to_owned(),
                    );
                };
                apply_external_codec_thread_args(&mut command, resource_policy);
                command
                    .arg("-f")
                    .arg("f32le")
                    .arg("-ar")
                    .arg(sample_rate.to_string())
                    .arg("-channel_layout")
                    .arg(layout)
                    .arg("-ac")
                    .arg(channel_layout.channel_count().to_string())
                    .arg("-i")
                    .arg(path);
            }
            TimelineAudioInput::Silent { sample_rate, channel_layout, analysis } => {
                let Some(layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                    return ResidentExportAttemptOutcome::Failed(
                        "resident video audio layout has no FFmpeg lowering".to_owned(),
                    );
                };
                apply_external_codec_thread_args(&mut command, resource_policy);
                command
                .arg("-f")
                .arg("lavfi")
                .arg("-i")
                .arg(format!(
                    "anullsrc=channel_layout={layout}:sample_rate={sample_rate},atrim=end_sample={}",
                    analysis.sample_frames
                ));
            }
            TimelineAudioInput::Disabled => {}
        }
        // FFmpeg scopes options to the next input/output file. Finish both
        // input groups before adding output mapping or the copy encoder.
        command.arg("-map").arg("0:v:0").arg("-c:v").arg("copy");
        // One or two MPEG-TS pictures without codec timing are too few for
        // demuxers to infer cadence. Supply the encoder's exact output rate
        // for the final sample duration. Keep the input packet timestamps.
        command.arg("-r:v").arg(format!("{frame_rate_num}/{frame_rate_den}"));
        // Resident admission requires progressive pictures. Preserve that
        // contract in the container even when HEVC omits picture-timing SEI.
        command.arg("-field_order").arg("progressive");
        match audio_input {
            TimelineAudioInput::PcmFile { .. } | TimelineAudioInput::Silent { .. } => {
                // The resident encoder and finite audio input already cover the
                // requested range. Shortest-stream termination can drop a video
                // frame at fractional rates when audio packet timing rounds.
                command.arg("-map").arg("1:a:0");
                apply_audio_codec_args(&mut command, audio);
            }
            TimelineAudioInput::Disabled => {
                command.arg("-an");
            }
        }
        // The resident encoder already wrote pixel format, range, CICP, cadence,
        // and sample aspect ratio into the coded stream. Adding the
        // generic pre-encode `scale`, `setsar`, or `pix_fmt` arguments here would
        // require a decode/filter/re-encode and is invalid with `-c:v copy`.
        apply_external_codec_thread_args(&mut command, resource_policy);
        command.arg("-f").arg(container_format(container)).arg(output_path);
        report(ExportProgress::encoding(0.98));
        let output = mondrian_media::run_supervised_command(
            &mut command,
            None,
            SupervisedProcessPolicy {
                stdout: SupervisedStreamCapture::Drain,
                stderr: SupervisedStreamCapture::Tail { limit_bytes: 64 * 1024 },
                ..SupervisedProcessPolicy::default()
            },
            cancel,
        );
        match output {
            Ok(output) if output.status.success() => {
                visual_session.visual_diagnostics.resident_encode_video_stream_copy_muxes =
                    visual_session
                        .visual_diagnostics
                        .resident_encode_video_stream_copy_muxes
                        .saturating_add(1);
                diagnostics.visual = visual_session.visual_diagnostics();
                report_diagnostics(diagnostics.clone());
                ResidentExportAttemptOutcome::Completed
            }
            Ok(output) => {
                let reason = String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("unknown FFmpeg remux failure")
                    .to_owned();
                ResidentExportAttemptOutcome::Failed(format!(
                    "resident video final stream-copy mux failed: {reason}"
                ))
            }
            Err(error) if error.is_canceled() && !error.has_cleanup_failure() => {
                ResidentExportAttemptOutcome::Cancelled
            }
            Err(error) => ResidentExportAttemptOutcome::Failed(format!(
                "resident video final stream-copy mux failed: {error}"
            )),
        }
    })();
    #[cfg(target_os = "macos")]
    {
        if let Err(error) = encoder.shutdown() {
            return ResidentExportAttemptOutcome::Failed(format!(
                "resident VideoToolbox consuming shutdown failed: {error}"
            ));
        }
        visual_session.visual_diagnostics.resident_encode_consuming_shutdown =
            encoder.diagnostics().consuming_shutdown;
    }
    if let Err(error) = visual_session.release_decode_sessions() {
        return ResidentExportAttemptOutcome::Failed(error);
    }
    let media_evidence = encoder.diagnostics();
    let renderer_evidence = adapter.diagnostics();
    visual_session.visual_diagnostics.resident_encode_packets = media_evidence.packets_written;
    visual_session.visual_diagnostics.resident_encode_cpu_pixel_readbacks = media_evidence
        .cpu_pixel_readbacks
        .saturating_add(renderer_evidence.cpu_pixel_readbacks);
    visual_session.visual_diagnostics.resident_encode_rawvideo_pipe_bytes = media_evidence
        .rawvideo_pipe_bytes
        .saturating_add(renderer_evidence.rawvideo_pipe_bytes);
    visual_session.visual_diagnostics.resident_encode_cpu_pixel_uploads = media_evidence
        .cpu_pixel_uploads
        .saturating_add(renderer_evidence.cpu_pixel_uploads);
    diagnostics.visual = visual_session.visual_diagnostics();
    report_diagnostics(diagnostics);
    outcome
}

fn validate_frozen_ancillary(config: &ExportConfig) -> Result<(), String> {
    let Some(program) = &config.frozen_ancillary else {
        return Ok(());
    };
    program.validate().map_err(|error| error.to_string())?;
    check_ancillary_export_selection(
        program,
        &config.preset,
        &config.timeline.sequence,
        config.timeline.range,
        &config.timeline.color_environment,
    )
}

/// Exact output selection used by canonical ANC and caption imports.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedAncillaryExportSelection {
    /// Canonical selected Timeline origin.
    pub source_start: TimelineTime,
    /// Resolved Program Output frame rate.
    pub output_frame_rate: Rational,
    /// Exact selected output duration.
    pub frame_count: u64,
}

/// Resolve supported ANC carriage using the sole Export range/cadence owner.
pub fn resolve_ancillary_export_selection(
    preset: &crate::preset::ExportPreset,
    sequence: &mondrian_timeline::Sequence,
    selection: crate::preset::TimelineExportRange,
    color_environment: &mondrian_core::ProjectColorEnvironment,
) -> Result<ResolvedAncillaryExportSelection, String> {
    if preset
        .professional_delivery()
        .is_none_or(|output| output.profile != ProfessionalDeliveryProfile::As11X9NabaHd720p5994)
    {
        return Err(
            "canonical ANC is only admitted by the implemented AS-11 ST436 delivery path"
                .to_owned(),
        );
    }
    let delivery =
        crate::delivery::resolve_export_delivery(preset, &sequence.settings, color_environment)
            .map_err(|error| error.to_string())?;
    let range = compute_sequence_render_range_with_cadence(
        sequence,
        selection,
        delivery.frame_rate,
        delivery.frame_sampling,
    )?;
    Ok(ResolvedAncillaryExportSelection {
        source_start: range.source_start,
        output_frame_rate: delivery.frame_rate,
        frame_count: range.total_frames,
    })
}

/// Check an already validated immutable ANC program against the sole Export
/// range/cadence resolver. Admission additionally validates every packet.
pub fn check_ancillary_export_selection(
    program: &mondrian_broadcast::FrozenAncillaryProgram,
    preset: &crate::preset::ExportPreset,
    sequence: &mondrian_timeline::Sequence,
    selection: crate::preset::TimelineExportRange,
    color_environment: &mondrian_core::ProjectColorEnvironment,
) -> Result<(), String> {
    let range = resolve_ancillary_export_selection(preset, sequence, selection, color_environment)?;
    if program.source_start() != range.source_start
        || program.output_frame_rate() != range.output_frame_rate
        || program.frame_count() != range.frame_count
    {
        return Err(
            "ANC source start, output frame rate or frame count does not match the selected export"
                .to_owned(),
        );
    }
    Ok(())
}

fn validate_snapshot_media_revisions(timeline: &TimelineExportSnapshot) -> Result<(), String> {
    for (asset_id, dependency) in &timeline.media {
        validate_snapshot_media_revision(*asset_id, dependency)?;
    }
    Ok(())
}

fn validate_snapshot_media_revision(
    asset_id: AssetId,
    dependency: &crate::preset::ExportMediaDependency,
) -> Result<(), String> {
    if !dependency.source_fingerprint.authorizes_reuse() {
        return Err(format!(
                "export source revision evidence admitted for the snapshot is incomplete: asset={} path={} admitted={:?}",
                asset_id,
                dependency.path.display(),
                dependency.source_fingerprint
            ));
    }
    let actual = MediaFileFingerprint::capture(dependency.path.as_path());
    if !actual.authorizes_reuse() {
        return Err(format!(
                "export source revision evidence cannot be observed completely: asset={} path={} actual={:?}",
                asset_id,
                dependency.path.display(),
                actual
            ));
    }
    if actual != dependency.source_fingerprint {
        return Err(format!(
            "export source revision changed: asset={} path={} admitted={:?} actual={:?}",
            asset_id,
            dependency.path.display(),
            dependency.source_fingerprint,
            actual
        ));
    }
    Ok(())
}

fn finalize_export_output(
    staging: OwnedPublicationFile,
    final_output: &Path,
    output_policy: ExportOutputPolicy,
) -> Result<DurableExportPublication, ExportPublicationFailure> {
    let partial_output = staging.path().to_path_buf();
    let publication_mode = match output_policy {
        ExportOutputPolicy::CreateNew => FilePublicationMode::CreateNew,
        ExportOutputPolicy::OverwriteExisting => FilePublicationMode::ReplaceExisting,
    };
    match staging.preserve_source_on_before_namespace_failure().publish(publication_mode) {
        Ok(evidence) => Ok(DurableExportPublication::from_storage(evidence)),
        Err(failure) => {
            let retained_partial_path =
                matches!(&failure, FilePublicationFailure::BeforeNamespace(_))
                    .then_some(partial_output);
            Err(ExportPublicationFailure::from_storage(
                failure,
                final_output,
                retained_partial_path,
            ))
        }
    }
}

fn prepare_timeline_audio_input(
    audio_codec: &AudioCodecConfig,
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> Result<TimelineAudioInput, JobExecutionResult> {
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
        return Err(JobExecutionResult::Cancelled);
    }
    if matches!(audio_codec, AudioCodecConfig::Disabled) {
        return Ok(TimelineAudioInput::Disabled);
    }

    let sample_rate = timeline.sequence.settings.audio_sample_rate.max(8_000);
    let channel_layout = timeline.sequence.settings.audio_channel_layout;
    let prepared_audio = timeline
        .prepared_execution()
        .and_then(|execution| execution.audio())
        .ok_or_else(|| {
            JobExecutionResult::Failed(
                "immutable export audio Program evidence was not admitted".to_owned(),
            )
        })?;
    if !prepared_audio.execution_demand().requires_execution() {
        let sample_frames = u64::try_from(
            timeline_audio_sample_range(range, sample_rate)
                .map_err(JobExecutionResult::Failed)?
                .1,
        )
        .map_err(|_| {
            JobExecutionResult::Failed(
                "audio sample-frame count exceeds loudness evidence capacity".to_owned(),
            )
        })?;
        return Ok(TimelineAudioInput::Silent {
            sample_rate,
            channel_layout,
            analysis: AudioLoudnessReport::digital_silence(sample_frames),
        });
    }

    let temp = tempfile::Builder::new()
        .prefix("mondrian-export-audio-")
        .suffix(".f32")
        .tempfile()
        .map_err(|error| {
            JobExecutionResult::Failed(format!("分配唯一导出音频临时文件失败: {error}"))
        })?;
    let temp_path = temp.path().to_path_buf();
    // The render helper creates the file itself, so drop the reserved handle
    // first; the unique path keeps concurrent jobs and reruns isolated.
    drop(temp);
    let mut temp_guard = ExportAudioTempFile::armed(&temp_path);
    let mut analysis = None;
    match render_timeline_audio_to_pcm_f32(
        temp_path.as_path(),
        timeline,
        prepared_audio.primary_output(),
        range,
        sample_rate,
        channel_layout,
        audio_owner,
        cancel,
        execution_gate,
        report,
        &mut analysis,
    ) {
        JobExecutionResult::ReversibleWorkCompleted => {
            let Some(analysis) = analysis else {
                return Err(JobExecutionResult::Failed(
                    "rendered audio completed without loudness/true-peak evidence".to_owned(),
                ));
            };
            temp_guard.defuse();
            Ok(TimelineAudioInput::PcmFile {
                path: temp_path,
                sample_rate,
                channel_layout,
                analysis,
            })
        }
        JobExecutionResult::Published(_) | JobExecutionResult::PublicationFailed(_) => {
            Err(JobExecutionResult::Failed(
                "audio preparation crossed publication authority inside reversible export work"
                    .to_owned(),
            ))
        }
        JobExecutionResult::Cancelled => Err(JobExecutionResult::Cancelled),
        JobExecutionResult::Failed(reason) => Err(JobExecutionResult::Failed(reason)),
    }
}

/// RAII cleanup for one export audio PCM artifact.
///
/// On any non-success path (or a panic) the guard removes the artifact and
/// logs the deletion failure instead of silently leaking a potentially
/// multi-gigabyte interleaved PCM file in the shared temp directory.
struct ExportAudioTempFile {
    path: Option<PathBuf>,
}

const EXPORT_AUDIO_SOURCE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const EXPORT_AUDIO_SOURCE_WINDOW_SECONDS: usize = 10;

#[derive(Debug, Clone, Copy)]
struct ExportAudioSourceClosureEvidence {
    external_cache_references: usize,
    cache: AudioSourceCacheShutdownEvidence,
}

impl ExportAudioSourceClosureEvidence {
    fn all_resources_released(self) -> bool {
        self.external_cache_references == 0 && self.cache.all_resources_released()
    }
}

struct ExportAudioSourceOwner<'a> {
    config: AudioSourceCacheConfig,
    sample_rate: Option<u32>,
    cache: Option<Arc<AudioSourceCache>>,
    report_owner: &'a mut dyn FnMut(ExportExecutionOwnerEvent),
}

impl<'a> ExportAudioSourceOwner<'a> {
    fn new(
        config: AudioSourceCacheConfig,
        report_owner: &'a mut dyn FnMut(ExportExecutionOwnerEvent),
    ) -> Self {
        Self {
            config,
            sample_rate: None,
            cache: None,
            report_owner,
        }
    }

    fn cache(&mut self, sample_rate: u32) -> Result<Arc<AudioSourceCache>, String> {
        if let Some(existing_rate) = self.sample_rate
            && existing_rate != sample_rate
        {
            return Err(format!(
                "export job attempted to reuse one audio source owner at {existing_rate} Hz and {sample_rate} Hz"
            ));
        }
        if let Some(cache) = self.cache.as_ref() {
            return Ok(Arc::clone(cache));
        }
        let cache = Arc::new(AudioSourceCache::new_bounded_with_sessions(
            sample_rate,
            EXPORT_AUDIO_SOURCE_WINDOW_SECONDS,
            self.config.entry_capacity,
            self.config.byte_budget,
            self.config.decoder_session_capacity,
        ));
        self.sample_rate = Some(sample_rate);
        self.cache = Some(Arc::clone(&cache));
        (self.report_owner)(ExportExecutionOwnerEvent::AudioSourceStarted);
        Ok(cache)
    }

    fn shutdown_until(mut self, deadline: Instant) -> Option<ExportAudioSourceClosureEvidence> {
        let cache = self.cache.take()?;
        cache.begin_shutdown();
        let evidence = match Arc::try_unwrap(cache) {
            Ok(cache) => ExportAudioSourceClosureEvidence {
                external_cache_references: 0,
                cache: cache.shutdown_until(deadline),
            },
            Err(cache) => {
                let external_cache_references = Arc::strong_count(&cache).saturating_sub(1);
                drop(cache);
                ExportAudioSourceClosureEvidence {
                    external_cache_references,
                    cache: AudioSourceCacheShutdownEvidence::default(),
                }
            }
        };
        (self.report_owner)(ExportExecutionOwnerEvent::AudioSourceClosed {
            all_resources_released: evidence.all_resources_released(),
        });
        Some(evidence)
    }
}

fn finish_export_with_audio_closure(
    outcome: JobExecutionResult,
    audio_closure: Option<ExportAudioSourceClosureEvidence>,
) -> JobExecutionResult {
    let Some(audio_closure) = audio_closure else {
        return outcome;
    };
    if audio_closure.all_resources_released() {
        return outcome;
    }
    let detail = format!("export audio source closure was incomplete: {audio_closure:?}");
    match outcome {
        JobExecutionResult::Published(_) | JobExecutionResult::PublicationFailed(_) => outcome,
        JobExecutionResult::Failed(reason) => {
            JobExecutionResult::Failed(format!("{reason}; {detail}"))
        }
        JobExecutionResult::ReversibleWorkCompleted | JobExecutionResult::Cancelled => {
            JobExecutionResult::Failed(detail)
        }
    }
}

impl ExportAudioTempFile {
    fn armed(path: &Path) -> Self {
        Self { path: Some(path.to_path_buf()) }
    }

    fn defuse(&mut self) {
        self.path = None;
    }
}

impl Drop for ExportAudioTempFile {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else { return };
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                "failed to remove export audio temporary artifact {}: {error}",
                path.display()
            );
        }
    }
}

fn export_audio_chunk_frames(sample_rate: u32) -> usize {
    (sample_rate as usize / 5).clamp(1_024, 16_384)
}

fn stem_pcm_progress(ratio: f32) -> ExportProgress {
    ExportProgress::preparing((0.02 + 0.70 * ratio).clamp(0.02, 0.72))
}

fn prepare_timeline_audio_delivery(
    timeline: &TimelineExportSnapshot,
    prepared_audio: &PreparedTimelineAudioOutputSnapshot,
    range: TimelineRenderRange,
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
    cache: &Arc<AudioSourceCache>,
    resource_grant: AudioRuntimeResourceGrant,
    processor_resolver: &dyn AudioProcessorResolver,
    native_child_settlement: Option<&mondrian_core::NativeChildSettlementRegistrar>,
) -> Result<AudioProgramDeliveryRuntime, String> {
    let resolver = ExportAudioMediaResolver { timeline, cache: Arc::clone(cache) };
    let contract = AudioRenderContract {
        sample_rate,
        channel_layout: timeline.sequence.settings.audio_channel_layout,
        max_block_frames: 16_384,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let public_time_range = range.time_range()?;
    let runtime =
        AudioProgramRuntime::build_from_precompiled_closure_for_range_observing_native_child_settlement(
            &timeline.sequence,
            &timeline.sequences,
            &resolver,
            processor_resolver,
            contract,
            Some(prepared_audio.root_program().output_id()),
            public_time_range,
            prepared_audio.closure(),
            resource_grant,
            native_child_settlement,
        )
        .map_err(|error| format!("编译导出音频 Program 失败（未使用降级混音）: {error}"))?;
    if runtime.execution_demand() != prepared_audio.execution_demand() {
        return Err(
            "prepared audio Runtime execution demand differs from admitted root Program evidence"
                .to_owned(),
        );
    }
    AudioProgramDeliveryRuntime::prepare_standard(runtime, channel_layout)
        .map_err(|error| format!("导出音频输出布局映射不可用: {error}"))
}

fn add_audio_runtime_footprint(
    total: AudioRuntimeResourceFootprint,
    next: AudioRuntimeResourceFootprint,
) -> Option<AudioRuntimeResourceFootprint> {
    Some(AudioRuntimeResourceFootprint {
        runtime_occurrences: total.runtime_occurrences.checked_add(next.runtime_occurrences)?,
        fixed_resident_bytes: total.fixed_resident_bytes.checked_add(next.fixed_resident_bytes)?,
        prepared_logical_bytes: total
            .prepared_logical_bytes
            .checked_add(next.prepared_logical_bytes)?,
        render_scratch_bytes: total.render_scratch_bytes.checked_add(next.render_scratch_bytes)?,
        processor_session_bytes: total
            .processor_session_bytes
            .checked_add(next.processor_session_bytes)?,
        compensation_delay_bytes: total
            .compensation_delay_bytes
            .checked_add(next.compensation_delay_bytes)?,
        parameter_event_bytes: total
            .parameter_event_bytes
            .checked_add(next.parameter_event_bytes)?,
        media_window_bytes: total.media_window_bytes.checked_add(next.media_window_bytes)?,
        nested_window_bytes: total.nested_window_bytes.checked_add(next.nested_window_bytes)?,
    })
}

fn validate_audio_runtime_footprint_grant(
    footprint: AudioRuntimeResourceFootprint,
    grant: AudioRuntimeResourceGrant,
) -> Result<(), String> {
    for (category, required, granted) in [
        (
            "runtime occurrences",
            footprint.runtime_occurrences,
            grant.max_runtime_occurrences,
        ),
        (
            "fixed resident bytes",
            footprint.fixed_resident_bytes,
            grant.max_fixed_resident_bytes,
        ),
        (
            "prepared logical bytes",
            footprint.prepared_logical_bytes,
            grant.max_prepared_logical_bytes,
        ),
    ] {
        if required > granted {
            return Err(format!(
                "audio-stem aggregate {category} require {required}, exceeding job grant {granted}"
            ));
        }
    }
    Ok(())
}

struct RenderedAudioStemPcm {
    path: PathBuf,
    _guard: ExportAudioTempFile,
    loudness: AudioLoudnessReport,
}

fn render_audio_stems_to_pcm_f32(
    timeline: &TimelineExportSnapshot,
    prepared_audio: &PreparedTimelineAudioSnapshot,
    range: TimelineRenderRange,
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
    audio_owner: &mut ExportAudioSourceOwner<'_>,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
) -> Result<Vec<RenderedAudioStemPcm>, JobExecutionResult> {
    struct ActiveStemPcm {
        path: PathBuf,
        writer: BufWriter<std::fs::File>,
        guard: ExportAudioTempFile,
        loudness: AudioLoudnessAnalyzer,
    }

    if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
        return Err(JobExecutionResult::Cancelled);
    }
    let cache = audio_owner.cache(sample_rate).map_err(JobExecutionResult::Failed)?;
    let resource_grant = execution_gate.resource_policy().audio_runtime_grant;
    let native_child_settlement = execution_gate.native_child_settlement_registrar();

    let batches = if prepared_audio.output_count() == 1 {
        // The only Runtime admits its full footprint against the job grant
        // during preparation. Measuring it separately would create a second
        // native instance without changing the grant.
        vec![vec![resource_grant]]
    } else {
        // Measure each Output before allocating disjoint grants to batches.
        let mut footprints = Vec::with_capacity(prepared_audio.output_count());
        for output in prepared_audio.outputs() {
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
                return Err(JobExecutionResult::Cancelled);
            }
            let delivery = prepare_timeline_audio_delivery(
                timeline,
                output,
                range,
                sample_rate,
                channel_layout,
                &cache,
                resource_grant,
                execution_gate.audio_processor_resolver(),
                native_child_settlement.as_ref(),
            )
            .map_err(JobExecutionResult::Failed)?;
            footprints.push(delivery.resource_footprint());
        }
        batch_stem_grants(&footprints, resource_grant).map_err(JobExecutionResult::Failed)?
    };

    let (start_sample, total_samples) =
        timeline_audio_sample_range(range, sample_rate).map_err(JobExecutionResult::Failed)?;
    let channels = channel_layout.channel_count();
    let chunk_frames_target = export_audio_chunk_frames(sample_rate);
    let cache_window_frames = usize::try_from(sample_rate)
        .unwrap_or(usize::MAX)
        .saturating_mul(EXPORT_AUDIO_SOURCE_WINDOW_SECONDS)
        .max(1);
    let cache_window_frames_i64 = i64::try_from(cache_window_frames).unwrap_or(i64::MAX);

    let mut outputs = prepared_audio.outputs();
    let mut rendered = Vec::with_capacity(prepared_audio.output_count());
    for grants in batches {
        let mut active = Vec::with_capacity(grants.len());
        let mut deliveries = Vec::with_capacity(grants.len());
        for resource_grant in grants {
            let output = outputs.next().expect("one grant per selected stem Output");
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
                return Err(JobExecutionResult::Cancelled);
            }
            let (file, path) = tempfile::Builder::new()
                .prefix("mondrian-export-stem-")
                .suffix(".f32")
                .tempfile()
                .and_then(|file| file.keep().map_err(|error| error.error))
                .map_err(|error| {
                    JobExecutionResult::Failed(format!(
                        "failed to create stem PCM temporary file: {error}"
                    ))
                })?;
            let guard = ExportAudioTempFile::armed(&path);
            let writer = BufWriter::new(file);
            let delivery = prepare_timeline_audio_delivery(
                timeline,
                output,
                range,
                sample_rate,
                channel_layout,
                &cache,
                resource_grant,
                execution_gate.audio_processor_resolver(),
                native_child_settlement.as_ref(),
            )
            .map_err(JobExecutionResult::Failed)?;
            let mut delivery = ExportAudioDelivery::new(delivery, cancel).map_err(|error| {
                if cancel.is_canceled() {
                    JobExecutionResult::Cancelled
                } else {
                    JobExecutionResult::Failed(error)
                }
            })?;
            delivery.enter_state(start_sample, cancel).map_err(|error| {
                if cancel.is_canceled() {
                    return JobExecutionResult::Cancelled;
                }
                JobExecutionResult::Failed(format!(
                    "failed to enter audio-stem continuity state: {error}"
                ))
            })?;
            let loudness =
                AudioLoudnessAnalyzer::new(sample_rate, channel_layout).map_err(|error| {
                    JobExecutionResult::Failed(format!(
                        "audio-stem loudness/true-peak contract is unavailable: {error}"
                    ))
                })?;
            active.push(ActiveStemPcm { path, guard, writer, loudness });
            deliveries.push(delivery);
        }

        let batch_size = active.len();
        audio_pcm::Plan {
            start: start_sample,
            frames: total_samples,
            block: chunk_frames_target,
            channels,
            cache_window: Some(cache_window_frames_i64),
        }
        .render(
            &mut deliveries,
            execution_gate,
            cancel,
            |index, pcm| {
                let stem = &mut active[index];
                audio_pcm::write_block(&mut stem.writer, &mut stem.loudness, pcm)
            },
            |completed| {
                let fraction = completed as f32 / total_samples as f32;
                let ratio = (rendered.len() as f32 + batch_size as f32 * fraction)
                    / prepared_audio.output_count() as f32;
                report(stem_pcm_progress(ratio));
            },
        )?;

        for mut stem in active {
            stem.writer.flush().map_err(|error| {
                JobExecutionResult::Failed(format!("failed to flush stem PCM: {error}"))
            })?;
            let loudness = stem.loudness.finish().map_err(|error| {
                JobExecutionResult::Failed(format!(
                    "failed to finish audio-stem loudness/true-peak analysis: {error}"
                ))
            })?;
            rendered.push(RenderedAudioStemPcm { path: stem.path, _guard: stem.guard, loudness });
        }
    }
    Ok(rendered)
}

fn render_timeline_audio_to_pcm_f32(
    output_path: &Path,
    timeline: &TimelineExportSnapshot,
    prepared_audio: &PreparedTimelineAudioOutputSnapshot,
    range: TimelineRenderRange,
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
    audio_owner: &mut ExportAudioSourceOwner<'_>,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    analysis_out: &mut Option<AudioLoudnessReport>,
) -> JobExecutionResult {
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
        return JobExecutionResult::Cancelled;
    }
    let file = match std::fs::File::create(output_path) {
        Ok(file) => file,
        Err(err) => {
            return JobExecutionResult::Failed(format!(
                "创建临时音频文件失败 {}: {}",
                output_path.display(),
                err
            ));
        }
    };
    let cache = match audio_owner.cache(sample_rate) {
        Ok(cache) => cache,
        Err(error) => return JobExecutionResult::Failed(error),
    };
    let native_child_settlement = execution_gate.native_child_settlement_registrar();
    {
        let delivery = match prepare_timeline_audio_delivery(
            timeline,
            prepared_audio,
            range,
            sample_rate,
            channel_layout,
            &cache,
            execution_gate.resource_policy().audio_runtime_grant,
            execution_gate.audio_processor_resolver(),
            native_child_settlement.as_ref(),
        ) {
            Ok(delivery) => delivery,
            Err(error) => return JobExecutionResult::Failed(error),
        };

        let (start_sample, total_samples) = match timeline_audio_sample_range(range, sample_rate) {
            Ok(sample_range) => sample_range,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        let mut loudness = match AudioLoudnessAnalyzer::new(sample_rate, channel_layout) {
            Ok(analyzer) => analyzer,
            Err(error) => {
                return JobExecutionResult::Failed(format!(
                    "导出音频响度/真峰值分析合同不可用: {error}"
                ));
            }
        };
        if total_samples == 0 {
            return match loudness.finish() {
                Ok(report) => {
                    *analysis_out = Some(report);
                    JobExecutionResult::ReversibleWorkCompleted
                }
                Err(error) => JobExecutionResult::Failed(format!(
                    "完成空导出音频响度/真峰值分析失败: {error}"
                )),
            };
        }
        let mut delivery = match ExportAudioDelivery::new(delivery, cancel) {
            Ok(delivery) => delivery,
            Err(_) if cancel.is_canceled() => return JobExecutionResult::Cancelled,
            Err(error) => return JobExecutionResult::Failed(error),
        };
        if let Err(error) = delivery.enter_state(start_sample, cancel) {
            if cancel.is_canceled() {
                return JobExecutionResult::Cancelled;
            }
            return JobExecutionResult::Failed(format!("进入导出音频连续性状态失败: {error}"));
        }

        let chunk_frames_target = export_audio_chunk_frames(sample_rate);
        let mut writer = BufWriter::new(file);
        let channels = channel_layout.channel_count();
        let result = audio_pcm::Plan {
            start: start_sample,
            frames: total_samples,
            block: chunk_frames_target,
            channels,
            cache_window: None,
        }
        .render(
            std::slice::from_mut(&mut delivery),
            execution_gate,
            cancel,
            |_, pcm| audio_pcm::write_block(&mut writer, &mut loudness, pcm),
            |rendered| {
                let ratio = rendered as f32 / total_samples as f32;
                report(ExportProgress::preparing(
                    (0.02 + 0.14 * ratio).clamp(0.02, 0.16),
                ));
            },
        );
        if let Err(error) = result {
            return error;
        }

        if let Err(err) = writer.flush() {
            return JobExecutionResult::Failed(format!("刷新临时音频文件失败: {}", err));
        }
        *analysis_out = match loudness.finish() {
            Ok(report) => Some(report),
            Err(error) => {
                return JobExecutionResult::Failed(format!(
                    "完成导出音频响度/真峰值分析失败: {error}"
                ));
            }
        };
        JobExecutionResult::ReversibleWorkCompleted
    }
}

fn timeline_audio_sample_range(
    range: TimelineRenderRange,
    sample_rate: u32,
) -> Result<(i64, usize), String> {
    if range.total_frames == 0 || sample_rate == 0 {
        return Ok((0, 0));
    }
    let rate = AudioSampleRate::new(sample_rate).map_err(|error| error.to_string())?;
    let time_range = range.time_range()?;
    let start_time = time_range.start;
    let end_time = time_range.end().map_err(|error| error.to_string())?;
    let start =
        AudioSamplePosition::from_timeline_time(start_time, rate, AudioSampleRounding::Nearest)
            .map_err(|error| error.to_string())?;
    let end = AudioSamplePosition::from_timeline_time(end_time, rate, AudioSampleRounding::Nearest)
        .map_err(|error| error.to_string())?;
    let samples = end.samples_since(start).map_err(|error| error.to_string())?;
    Ok((
        start.sample(),
        usize::try_from(samples.max(0)).map_err(|_| "导出音频样本范围超出支持范围".to_owned())?,
    ))
}

struct ExportAudioMediaResolver<'a> {
    timeline: &'a TimelineExportSnapshot,
    cache: Arc<AudioSourceCache>,
}

impl AudioMediaResolver for ExportAudioMediaResolver<'_> {
    fn resolve(
        &self,
        asset_id: AssetId,
        component_id: AudioSourceComponentId,
        sample_rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        if self.cache.sample_rate() != sample_rate {
            return Err(format!(
                "audio source cache rate {} does not match export render rate {}",
                self.cache.sample_rate(),
                sample_rate
            ));
        }
        let dependency = self
            .timeline
            .media
            .get(&asset_id)
            .ok_or_else(|| format!("Asset {asset_id} has no export media dependency"))?;
        let selection = dependency.audio_components.get(&component_id).ok_or_else(|| {
            format!(
                "audio Component {component_id} has no frozen stream binding for Asset {asset_id}"
            )
        })?;
        let source =
            self.cache.open(dependency.path.as_path(), selection.clone()).map_err(|error| {
                format!(
                    "failed to open bounded audio source Asset {asset_id} at {}: {error}",
                    dependency.path.display()
                )
            })?;
        Ok(ResolvedAudioSource::new(
            source.channel_layout(),
            Arc::new(ExportDecodedAudioSource(source)),
        ))
    }
}

struct ExportDecodedAudioSource(mondrian_media::AudioSourceReader);

impl AudioDecodedSource for ExportDecodedAudioSource {
    fn read_interleaved(
        &self,
        start_frame: i64,
        frames: usize,
        destination: &mut [f32],
        cancellation: &mondrian_core::ExecutionCancellationToken,
    ) -> Result<(), String> {
        self.0
            .read_interleaved_cancellable(start_frame, frames, destination, cancellation)
            .map_err(|error| error.to_string())
    }
}

fn preflight_timeline_visual_range_at_resolution(
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    field_order: mondrian_core::timeline_data::FieldOrder,
    root_resolution: Resolution,
    root_color_context: ProgramColorContext,
    resident_candidate: bool,
    cancel: &ExecutionCancellationToken,
    mut allow_next_frame: impl FnMut() -> bool,
    visual_session: &mut ExportVisualRenderSession,
) -> Result<bool, JobExecutionResult> {
    let mut sequential = mondrian_effects::EffectSequentialRenderPreflight::default();
    let mut independent_cpu_peak = (range.total_frames > 1
        && field_order == mondrian_core::timeline_data::FieldOrder::Progressive)
        .then_some(0_u64);
    let mut direct_cpu_range = range.total_frames >= native_image_ranges::MIN_FRAMES;
    let mut resident_visual_range = resident_candidate;
    for index in 0..range.total_frames {
        if !allow_next_frame() {
            return Err(JobExecutionResult::Cancelled);
        }
        let progressive_position = || {
            range
                .evaluation_frame(index)
                .map(|frame| FramePosition::new(frame, timeline.sequence.time_base()))
        };
        let positions = if field_order == mondrian_core::timeline_data::FieldOrder::Progressive {
            [
                Some(progressive_position().map_err(JobExecutionResult::Failed)?),
                None,
            ]
        } else {
            [
                Some(
                    range
                        .interlaced_evaluation_position(index, false)
                        .map_err(JobExecutionResult::Failed)?,
                ),
                Some(
                    range
                        .interlaced_evaluation_position(index, true)
                        .map_err(JobExecutionResult::Failed)?,
                ),
            ]
        };
        for position in positions.into_iter().flatten() {
            let closure = prepare_export_visual_frame_closure(
                timeline,
                visual_session,
                cancel,
                &timeline.sequence,
                position,
                root_resolution,
                root_color_context.clone(),
                TimelineVisualExecutionIntent::Export,
                None,
                Some(&mut sequential),
            )
            .map_err(|reason| {
                if cancel.is_canceled() {
                    JobExecutionResult::Cancelled
                } else {
                    JobExecutionResult::Failed(format!(
                        "export visual closure preflight failed at root sample {position:?}: {reason}"
                    ))
                }
            })?;
            let materialization_bytes =
                data_planes::active_bytes(&closure).map_err(JobExecutionResult::Failed)?;
            independent_cpu_peak = independent_cpu_peak
                .filter(|_| {
                    closure
                        .nodes()
                        .iter()
                        .all(|node| node.evaluation().payload().heterogeneous.is_empty())
                        && closure.permits_independent_cpu_owners()
                })
                .map(|peak| peak.max(materialization_bytes));
            direct_cpu_range = direct_cpu_range
                && independent_cpu_peak.is_some()
                && native_image_ranges::direct_cpu_filter(&closure);
            // The native encoder requires every selected root and nested sample
            // to be GPU-native. Reuse the normal frame admission during the
            // existing range preflight, before any video frame is submitted.
            let gpu_supported = (resident_visual_range || direct_cpu_range)
                && visual_session.resource_policy.opportunistic_gpu_acceleration
                && prepared_export_visual_closure_supports_gpu(
                    &closure,
                    &timeline.media,
                    &mut visual_session.composite_scratch,
                );
            resident_visual_range &= gpu_supported;
            direct_cpu_range &= !gpu_supported;
            visual_session
                .composite_scratch
                .admit_cpu_active_working_set(
                    materialization_bytes,
                    TimelineCpuCompositePrecision::Float32,
                )
                .map_err(|error| {
                    JobExecutionResult::Failed(format!(
                        "export visual closure exceeds its CPU working-set grant at root sample {position:?}: {error}"
                    ))
                })?;
            if cancel.is_canceled() {
                return Err(JobExecutionResult::Cancelled);
            }
        }
    }
    let sequential = sequential
        .seal()
        .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
    visual_session
        .composite_scratch
        .begin_sequential_render(sequential)
        .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
    visual_session.route_contracts_sealed = true;
    visual_session.visual_diagnostics.independent_cpu_materialization_peak_bytes =
        independent_cpu_peak;
    visual_session.direct_cpu_range = direct_cpu_range;
    Ok(resident_visual_range)
}

fn process_supervision_failure(
    operation: &str,
    error: SupervisedProcessError,
) -> JobExecutionResult {
    if error.is_canceled() && !error.has_cleanup_failure() {
        JobExecutionResult::Cancelled
    } else {
        JobExecutionResult::Failed(format!("{operation}失败: {error}"))
    }
}

fn write_timeline_frames(
    child: &mut SupervisedChild,
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    width: u32,
    height: u32,
    alpha_mode: ExportAlphaMode,
    delivery: &ResolvedExportDeliveryContract,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    visual_session: &mut ExportVisualRenderSession,
    observations: ExportRenderObservations<'_>,
) -> JobExecutionResult {
    render_timeline_frames_with_sink(
        timeline,
        range,
        width,
        height,
        alpha_mode,
        delivery,
        cancel,
        FrameSchedule::Queue(execution_gate),
        report,
        report_diagnostics,
        visual_session,
        observations,
        &mut |_index, canvas: &mut Vec<u8>| {
            let owned = std::mem::take(canvas);
            match child.write_owned(owned, cancel) {
                Ok(returned) => {
                    *canvas = returned;
                    Ok(())
                }
                Err(error) => Err(process_supervision_failure("写入 ffmpeg 视频管道", error)),
            }
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn write_native_image_sequence_frames(
    staging: &mut OwnedPublicationDirectory,
    contract: ImageSequenceValidationContract,
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    delivery: &ResolvedExportDeliveryContract,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    mut visual_session: ExportVisualRenderSession,
    observations: ExportRenderObservations<'_>,
) -> JobExecutionResult {
    if let Some(plan) = native_image_ranges::Plan::admit(
        &visual_session,
        contract,
        export_frame_contract(delivery),
        observations,
    ) {
        return plan.render(
            staging,
            contract,
            timeline,
            range,
            delivery,
            cancel,
            execution_gate,
            report,
            report_diagnostics,
            visual_session,
            observations,
        );
    }
    let policy = visual_session.resource_policy;
    let encode_ahead_bytes =
        if range.total_frames > 1 && policy.cpu_visual_execution.worker_threads() > 1 {
            policy.image_encode_ahead_bytes
        } else {
            0
        };
    let directory = staging.path().to_owned();
    native_image_sink::with_native_image_sink(
        native_image_sink::NativeImageDestination {
            directory: &directory,
            frame_indices: 0..range.total_frames,
            on_written: &mut |name| staging.schedule_file_sync(name),
        },
        contract,
        export_frame_contract(delivery),
        cancel,
        visual_session.composite_scratch.cpu_visual_execution_lease(),
        encode_ahead_bytes,
        |sink| {
            render_timeline_frames_with_sink(
                timeline,
                range,
                contract.width,
                contract.height,
                contract.alpha_mode,
                delivery,
                cancel,
                FrameSchedule::Queue(execution_gate),
                report,
                report_diagnostics,
                &mut visual_session,
                observations,
                sink,
            )
        },
    )
}

#[derive(Debug, Clone, Copy)]
struct ExportRenderInitialDiagnostics {
    asset_issue_summary: VideoColorDiagnosticIssueAggregate,
    audio_analysis: Option<AudioLoudnessReport>,
}

#[derive(Debug, Clone, Copy)]
struct ExportRenderObservations<'a> {
    broadcast_qc_profile: Option<&'a mondrian_broadcast::BroadcastQcProfile>,
    initial_diagnostics: ExportRenderInitialDiagnostics,
}

#[derive(Debug, Clone, Copy)]
struct ExportDeliveryPixelContract {
    frame: ExportFrameContract,
    legalizer: SignalLegalizer,
    associated_alpha: bool,
}

trait ExportFrameSink {
    fn write(&mut self, index: u64, canvas: &mut Vec<u8>) -> Result<(), JobExecutionResult>;

    fn drain(&mut self) -> Result<(), JobExecutionResult> {
        Ok(())
    }
}

impl<F> ExportFrameSink for F
where
    F: FnMut(u64, &mut Vec<u8>) -> Result<(), JobExecutionResult>,
{
    fn write(&mut self, index: u64, canvas: &mut Vec<u8>) -> Result<(), JobExecutionResult> {
        self(index, canvas)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResidentVideoExportPlan {
    codec: ResidentEncodeCodec,
    bit_depth: ResidentEncodeBitDepth,
    colorimetry: ResidentEncodeColorimetry,
    full_range: bool,
    keyframe_interval_frames: u32,
    max_b_frames: u32,
    quantizer: u8,
    surface_pool_size: u32,
}

fn qualify_resident_video_export(
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
    alpha_mode: ExportAlphaMode,
    policy: service::ExportExecutionResourcePolicy,
) -> Result<ResidentVideoExportPlan, ExportResidentEncodeBlocker> {
    if !policy.opportunistic_gpu_acceleration {
        return Err(ExportResidentEncodeBlocker::ResourceGrant);
    }
    if delivery.field_order != mondrian_core::timeline_data::FieldOrder::Progressive {
        return Err(ExportResidentEncodeBlocker::Signal);
    }
    let ResolvedExportArtifactEncoding::MediaFile { video, .. } = &delivery.artifact else {
        return Err(ExportResidentEncodeBlocker::UnsupportedCodec);
    };
    let (codec, bit_depth, rate_control) = match (video, delivery.bit_depth) {
        (
            VideoCodecConfig::Hevc { profile: HevcProfile::Main, rate_control },
            DeliveryBitDepth::Eight,
        ) => (
            ResidentEncodeCodec::Hevc,
            ResidentEncodeBitDepth::Eight,
            *rate_control,
        ),
        (
            VideoCodecConfig::Hevc { profile: HevcProfile::Main10, rate_control },
            DeliveryBitDepth::Ten,
        ) => (
            ResidentEncodeCodec::Hevc,
            ResidentEncodeBitDepth::Ten,
            *rate_control,
        ),
        (
            VideoCodecConfig::H264 {
                profile: crate::preset::H264Profile::High,
                rate_control,
            },
            DeliveryBitDepth::Eight,
        ) => (
            ResidentEncodeCodec::H264High,
            ResidentEncodeBitDepth::Eight,
            *rate_control,
        ),
        _ => return Err(ExportResidentEncodeBlocker::UnsupportedCodec),
    };
    if delivery.chroma_sampling != ExportChromaSampling::Yuv420 {
        return Err(ExportResidentEncodeBlocker::UnsupportedCodec);
    }
    if alpha_mode != ExportAlphaMode::FlattenBlack {
        return Err(ExportResidentEncodeBlocker::AlphaPreservation);
    }
    if delivery.legalizer.is_active() {
        return Err(ExportResidentEncodeBlocker::Legalizer);
    }
    if timeline
        .sequence
        .settings
        .delivery
        .static_hdr_metadata_policy
        .writes_authored_metadata()
    {
        return Err(ExportResidentEncodeBlocker::StaticHdrMetadata);
    }
    if rate_control.max_bitrate_kbps.is_some() || rate_control.buffer_size_kbits.is_some() {
        return Err(ExportResidentEncodeBlocker::RateControl);
    }
    let colorimetry = match delivery.color_target.color_space {
        ColorSpace::Rec709 => ResidentEncodeColorimetry::Rec709,
        ColorSpace::Rec2100Pq => ResidentEncodeColorimetry::Rec2100Pq,
        ColorSpace::Rec2100Hlg => ResidentEncodeColorimetry::Rec2100Hlg,
        _ => return Err(ExportResidentEncodeBlocker::Signal),
    };
    let full_range = match delivery.video_range {
        VideoRange::Full => true,
        VideoRange::Legal => false,
    };
    if full_range && colorimetry == ResidentEncodeColorimetry::Rec2100Pq {
        return Err(ExportResidentEncodeBlocker::Signal);
    }
    let (keyframe_interval_frames, max_b_frames) = match delivery.video_coding {
        crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames,
            max_b_frames,
            closed_gop: true,
            scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
        } => (keyframe_interval_frames, u32::from(max_b_frames)),
        _ => return Err(ExportResidentEncodeBlocker::CodingStructure),
    };
    if policy.resident_encoder_surfaces < 2 {
        return Err(ExportResidentEncodeBlocker::ResourceGrant);
    }
    let bytes_per_pixel_x2 = match bit_depth {
        ResidentEncodeBitDepth::Eight => 3_u128,
        ResidentEncodeBitDepth::Ten => 6_u128,
    };
    let pool_bytes_x2 = u128::from(delivery.resolution.width)
        .checked_mul(u128::from(delivery.resolution.height))
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel_x2))
        .and_then(|bytes| bytes.checked_mul(u128::from(policy.resident_encoder_surfaces)))
        .ok_or(ExportResidentEncodeBlocker::ResourceGrant)?;
    #[cfg(target_os = "macos")]
    let pool_bytes_x2 = pool_bytes_x2
        + 2 * u128::from(
            mondrian_renderer::ResidentEncodeAdapterContract {
                width: delivery.resolution.width,
                height: delivery.resolution.height,
                frame_rate_num: u32::try_from(delivery.frame_rate.num)
                    .map_err(|_| ExportResidentEncodeBlocker::Signal)?,
                frame_rate_den: u32::try_from(delivery.frame_rate.den)
                    .map_err(|_| ExportResidentEncodeBlocker::Signal)?,
                bit_depth,
                colorimetry,
                full_range,
                chroma_location: mondrian_media::ResidentEncodeChromaLocation::Left,
                max_frames_in_flight: policy.resident_encoder_surfaces as usize,
            }
            .compute_transport_byte_len()
            .map_err(|_| ExportResidentEncodeBlocker::ResourceGrant)?,
        );
    if pool_bytes_x2 > u128::from(policy.resident_encoder_surface_bytes).saturating_mul(2) {
        return Err(ExportResidentEncodeBlocker::ResourceGrant);
    }
    Ok(ResidentVideoExportPlan {
        codec,
        bit_depth,
        colorimetry,
        full_range,
        keyframe_interval_frames,
        max_b_frames,
        quantizer: rate_control.crf,
        surface_pool_size: policy.resident_encoder_surfaces,
    })
}

impl ExportDeliveryPixelContract {
    fn from_delivery(delivery: &ResolvedExportDeliveryContract) -> Self {
        let frame = export_frame_contract(delivery);
        let associated_alpha = matches!(
            delivery.artifact,
            ResolvedExportArtifactEncoding::ImageSequence { format }
                if image_sequence_uses_associated_alpha(format, frame)
        );
        Self {
            frame,
            legalizer: delivery.legalizer,
            associated_alpha,
        }
    }

    const fn unmodified(frame: ExportFrameContract) -> Self {
        Self {
            frame,
            legalizer: SignalLegalizer::Off,
            associated_alpha: false,
        }
    }

    fn pack_float(
        self,
        rgba: &[f32],
        alpha: ColorFrameAlpha,
        canvas: &mut Vec<u8>,
    ) -> Result<Vec<u8>, crate::frame_contract::ExportFramePackingError> {
        if self.associated_alpha {
            ExportFrameContract::pack_associated_gbra_f32(rgba, alpha)
        } else {
            self.frame.pack_rgba_f32_into(rgba, std::mem::take(canvas))
        }
    }
}

enum FrameSchedule<'a> {
    Queue(&'a service::ExportExecutionGate),
    Independent(&'a native_image_ranges::Owner),
}

fn render_timeline_frames_with_sink(
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    width: u32,
    height: u32,
    alpha_mode: ExportAlphaMode,
    delivery: &ResolvedExportDeliveryContract,
    cancel: &ExecutionCancellationToken,
    schedule: FrameSchedule<'_>,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    visual_session: &mut ExportVisualRenderSession,
    observations: ExportRenderObservations<'_>,
    sink: &mut impl ExportFrameSink,
) -> JobExecutionResult {
    let delivery_pixels = ExportDeliveryPixelContract::from_delivery(delivery);
    let frame_contract = delivery_pixels.frame;
    let root_color_context = match resolved_export_color_context(timeline, delivery) {
        Ok(context) => context,
        Err(error) => return JobExecutionResult::Failed(error),
    };
    let total = range.total_frames.max(1);
    let mut canvas = Vec::new();
    if let Err(error) = frame_contract.prepare_canvas(&mut canvas, width, height) {
        return JobExecutionResult::Failed(error.to_string());
    }
    let mut first_field_canvas = Vec::new();
    let mut second_field_canvas = Vec::new();
    let picture_sampling = mondrian_renderer::picture_sampling::ProgramPictureSampling::new(
        timeline.sequence.time_base(),
        delivery.field_order,
    );
    let mut diagnostics = ExportJobDiagnostics::default();
    diagnostics
        .color
        .record_asset_issue_summary(observations.initial_diagnostics.asset_issue_summary);
    diagnostics.audio = observations.initial_diagnostics.audio_analysis;
    let mut broadcast_qc = match prepare_export_broadcast_qc(
        observations.broadcast_qc_profile,
        width,
        height,
        delivery.color_target.color_space,
    ) {
        Ok(session) => session,
        Err(error) => return JobExecutionResult::Failed(error),
    };

    let indices = match schedule {
        FrameSchedule::Queue(_) => 0..total,
        FrameSchedule::Independent(owner) => owner.indices.clone(),
    };
    for index in indices {
        let boundary = match schedule {
            FrameSchedule::Queue(gate) => {
                gate.wait_at_boundary_before_yield(ExportProgressPhase::Rendering, cancel, || {
                    sink.drain()
                })
            }
            FrameSchedule::Independent(owner) => owner.before_frame(sink),
        };
        if let Err(outcome) = boundary {
            finish_incomplete_export_broadcast_qc(
                &mut broadcast_qc,
                &mut diagnostics,
                report_diagnostics,
            );
            return outcome;
        }

        let mut frame_color_counts = InputColorResolutionSourceCounts::default();
        let mut frame_stage_diagnostics = RenderColorStageDiagnostics::default();
        let mut frame_composite_diagnostics = TimelineCompositeDiagnostics::default();
        let samples = match picture_sampling.samples(index) {
            Ok(samples) => samples,
            Err(error) => return JobExecutionResult::Failed(error.to_string()),
        };
        // Both fields belong to one delivery frame. Keep diagnostics, cancellation
        // and the sequential visual session bound for the whole sample pair.
        let mut render_context = ExportFrameRenderContext {
            media: &timeline.media,
            color_environment: &timeline.color_environment,
            alpha_mode,
            delivery_pixels,
            input_color_counts: Some(&mut frame_color_counts),
            stage_diagnostics: Some(&mut frame_stage_diagnostics),
            composite_diagnostics: Some(&mut frame_composite_diagnostics),
            export_diagnostics: Some(&mut diagnostics.color),
            visual_session,
            cancellation: cancel,
        };
        let mut render_sample = |position, pixels: &mut Vec<u8>| {
            render_sequence_sample_into(
                timeline,
                &mut render_context,
                &timeline.sequence,
                position,
                Resolution { width, height },
                root_color_context.clone(),
                SequenceRenderTarget::Deliverable(pixels),
            )
        };
        let render_result = match samples {
            mondrian_renderer::picture_sampling::ProgramPictureSamples::Progressive(_) => {
                let timeline_frame = match range.evaluation_frame(index) {
                    Ok(frame) => frame,
                    Err(error) => return JobExecutionResult::Failed(error),
                };
                render_sample(
                    FramePosition::new(timeline_frame, timeline.sequence.time_base()),
                    &mut canvas,
                )
            }
            mondrian_renderer::picture_sampling::ProgramPictureSamples::Interlaced {
                first,
                second,
            } => {
                let first = match range.interlaced_evaluation_position(index, false) {
                    Ok(position) => first.with_position(position),
                    Err(error) => return JobExecutionResult::Failed(error),
                };
                let second = match range.interlaced_evaluation_position(index, true) {
                    Ok(position) => second.with_position(position),
                    Err(error) => return JobExecutionResult::Failed(error),
                };
                render_sample(first.position(), &mut first_field_canvas)
                    .and_then(|()| render_sample(second.position(), &mut second_field_canvas))
                    .and_then(|()| {
                        crate::interlaced_delivery::assemble_interlaced_program_frame(
                            frame_contract,
                            width,
                            height,
                            first,
                            &first_field_canvas,
                            second,
                            &second_field_canvas,
                            &mut canvas,
                        )
                        .map_err(|error| error.to_string())
                    })
            }
        };
        diagnostics.color.record_frame_diagnostics(
            frame_color_counts,
            frame_stage_diagnostics,
            frame_composite_diagnostics,
        );
        diagnostics.visual = visual_session.visual_diagnostics();
        report_diagnostics(diagnostics.clone());
        match render_result {
            Ok(()) => {}
            Err(_) if cancel.is_canceled() => {
                finish_incomplete_export_broadcast_qc(
                    &mut broadcast_qc,
                    &mut diagnostics,
                    report_diagnostics,
                );
                return JobExecutionResult::Cancelled;
            }
            Err(err) => {
                finish_incomplete_export_broadcast_qc(
                    &mut broadcast_qc,
                    &mut diagnostics,
                    report_diagnostics,
                );
                return JobExecutionResult::Failed(format!(
                    "渲染时间线图像失败（output_frame={}）: {}",
                    index, err
                ));
            }
        }

        if let Some(session) = broadcast_qc.as_mut() {
            let rgba = match frame_contract.to_rgba_f32(&canvas) {
                Ok(rgba) => rgba,
                Err(error) => {
                    finish_incomplete_export_broadcast_qc(
                        &mut broadcast_qc,
                        &mut diagnostics,
                        report_diagnostics,
                    );
                    return JobExecutionResult::Failed(format!(
                        "broadcast QC delivery-picture readback failed: {error}"
                    ));
                }
            };
            if let Err(error) = session.push(mondrian_broadcast::BroadcastQcFrame {
                frame_index: index,
                rgba: bytemuck::cast_slice(&rgba),
            }) {
                finish_incomplete_export_broadcast_qc(
                    &mut broadcast_qc,
                    &mut diagnostics,
                    report_diagnostics,
                );
                return JobExecutionResult::Failed(format!(
                    "broadcast QC frame analysis failed: {error}"
                ));
            }
        }

        if let Err(outcome) = sink.write(index, &mut canvas) {
            finish_incomplete_export_broadcast_qc(
                &mut broadcast_qc,
                &mut diagnostics,
                report_diagnostics,
            );
            return outcome;
        }

        report(frame_progress(index + 1, total));
    }

    if let Err(outcome) = sink.drain() {
        finish_incomplete_export_broadcast_qc(
            &mut broadcast_qc,
            &mut diagnostics,
            report_diagnostics,
        );
        return outcome;
    }

    if let Err(error) = visual_session.composite_scratch.finish_sequential_render() {
        finish_incomplete_export_broadcast_qc(
            &mut broadcast_qc,
            &mut diagnostics,
            report_diagnostics,
        );
        return JobExecutionResult::Failed(error.to_string());
    }

    if let Some(session) = broadcast_qc.take() {
        let report = match session.finish(true) {
            Ok(report) => report,
            Err(error) => {
                return JobExecutionResult::Failed(format!(
                    "broadcast QC report finalization failed: {error}"
                ));
            }
        };
        let verdict = report.verdict;
        diagnostics.broadcast_qc = Some(report);
        report_diagnostics(diagnostics.clone());
        if matches!(
            verdict,
            mondrian_broadcast::BroadcastQcVerdict::Fail
                | mondrian_broadcast::BroadcastQcVerdict::Incomplete
        ) {
            return JobExecutionResult::Failed(format!(
                "broadcast QC publication gate rejected profile {} with verdict {verdict:?}",
                diagnostics
                    .broadcast_qc
                    .as_ref()
                    .map(|report| report.profile_id.as_str())
                    .unwrap_or("<missing>")
            ));
        }
    }

    JobExecutionResult::ReversibleWorkCompleted
}

fn frame_progress(rendered: u64, total: u64) -> ExportProgress {
    let ratio = rendered as f32 / total as f32;
    ExportProgress::rendering((0.18 + 0.72 * ratio).clamp(0.18, 0.92), rendered, total)
}

fn prepare_export_broadcast_qc(
    profile: Option<&mondrian_broadcast::BroadcastQcProfile>,
    width: u32,
    height: u32,
    color_space: ColorSpace,
) -> Result<Option<mondrian_broadcast::BroadcastQcSession>, String> {
    let Some(profile) = profile else {
        return Ok(None);
    };
    if profile.observation_tap
        != mondrian_broadcast::BroadcastQcObservationTap::DeliveryPictureAfterLegalizer
    {
        return Err(
            "Export currently admits broadcast QC only at the post-Legalizer delivery-picture tap"
                .to_owned(),
        );
    }
    if profile.active_picture.raster_width != width
        || profile.active_picture.raster_height != height
    {
        return Err(format!(
            "broadcast QC profile raster {}x{} differs from delivery {}x{}",
            profile.active_picture.raster_width,
            profile.active_picture.raster_height,
            width,
            height
        ));
    }
    if profile.signal_color_space != color_space {
        return Err(format!(
            "broadcast QC profile color {:?} differs from delivery {:?}",
            profile.signal_color_space, color_space
        ));
    }
    mondrian_broadcast::BroadcastQcSession::new(profile.clone())
        .map(Some)
        .map_err(|error| format!("broadcast QC profile is invalid: {error}"))
}

fn finish_incomplete_export_broadcast_qc(
    session: &mut Option<mondrian_broadcast::BroadcastQcSession>,
    diagnostics: &mut ExportJobDiagnostics,
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
) {
    let Some(session) = session.take() else {
        return;
    };
    if let Ok(report) = session.finish(false) {
        diagnostics.broadcast_qc = Some(report);
        report_diagnostics(diagnostics.clone());
    }
}

/// Build the export output boundary from the resolved color context.
///
/// The renderer resolves the product-level output-transform intent. Preview
/// and export therefore cannot independently reinterpret Mondrian Standard,
/// an explicit OCIO view, or a colorimetric delivery.
fn export_output_boundary_from_context(
    color_context: &ProgramColorContext,
) -> Result<ProgramOutputBoundary, String> {
    ProgramOutputModule::boundary(ProgramOutputRole::Export, color_context)
        .map_err(|error| error.to_string())
}

fn export_delivery_output_boundary(
    color_context: &ProgramColorContext,
    delivery: ExportDeliveryPixelContract,
) -> Result<ProgramOutputBoundary, String> {
    let boundary = export_output_boundary_from_context(color_context)?;
    Ok(if delivery.associated_alpha {
        boundary.with_linear_association_preserved()
    } else {
        boundary
    })
}

fn resolved_export_color_context(
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
) -> Result<ProgramColorContext, String> {
    let context = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .map_err(|error| format!("invalid root Program color context: {error}"))?;
    context
        .for_export_output(
            delivery.color_target.color_space,
            delivery.color_target.tone_map,
            delivery.color_target.output_transform.clone(),
        )
        .map_err(|error| format!("invalid export Program color context: {error}"))
}

fn render_timeline_frame_into(
    timeline: &TimelineExportSnapshot,
    timeline_frame: i64,
    width: u32,
    height: u32,
    alpha_mode: ExportAlphaMode,
    canvas: &mut Vec<u8>,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&mut RenderColorStageDiagnostics>,
    composite_diagnostics: Option<&mut TimelineCompositeDiagnostics>,
    export_diagnostics: Option<&mut ExportJobColorDiagnostics>,
) -> Result<(), String> {
    let mut visual_session = ExportVisualRenderSession::for_timeline(
        0,
        service::ExportExecutionResourcePolicy::default(),
        timeline,
    )?;
    let frame_contract =
        ExportFrameContract::from_bit_depth(timeline.sequence.settings.delivery.bit_depth);
    let color_context = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .map_err(|error| format!("invalid root Program color context: {error}"))?;
    render_timeline_frame_into_with_session(
        timeline,
        timeline_frame,
        width,
        height,
        alpha_mode,
        color_context,
        ExportDeliveryPixelContract::unmodified(frame_contract),
        canvas,
        input_color_counts,
        stage_diagnostics,
        composite_diagnostics,
        export_diagnostics,
        &mut visual_session,
    )
}

fn render_timeline_frame_into_with_session(
    timeline: &TimelineExportSnapshot,
    timeline_frame: i64,
    width: u32,
    height: u32,
    alpha_mode: ExportAlphaMode,
    color_context: ProgramColorContext,
    delivery_pixels: ExportDeliveryPixelContract,
    canvas: &mut Vec<u8>,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&mut RenderColorStageDiagnostics>,
    composite_diagnostics: Option<&mut TimelineCompositeDiagnostics>,
    export_diagnostics: Option<&mut ExportJobColorDiagnostics>,
    visual_session: &mut ExportVisualRenderSession,
) -> Result<(), String> {
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode,
        delivery_pixels,
        input_color_counts,
        stage_diagnostics,
        composite_diagnostics,
        export_diagnostics,
        visual_session,
        cancellation: &ExecutionCancellationToken::new(),
    };
    render_sequence_frame_into(
        timeline,
        &mut render_context,
        &timeline.sequence,
        timeline_frame,
        Resolution { width, height },
        color_context,
        SequenceRenderTarget::Deliverable(canvas),
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn render_timeline_frame_resident_with_session_cancellable(
    timeline: &TimelineExportSnapshot,
    timeline_frame: i64,
    width: u32,
    height: u32,
    alpha_mode: ExportAlphaMode,
    color_context: ProgramColorContext,
    delivery_pixels: ExportDeliveryPixelContract,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&mut RenderColorStageDiagnostics>,
    composite_diagnostics: Option<&mut TimelineCompositeDiagnostics>,
    export_diagnostics: Option<&mut ExportJobColorDiagnostics>,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
) -> Result<GpuResidentEncoderInputLease, String> {
    let mut output = None;
    let mut render_context = ExportFrameRenderContext {
        media: &timeline.media,
        color_environment: &timeline.color_environment,
        alpha_mode,
        delivery_pixels,
        input_color_counts,
        stage_diagnostics,
        composite_diagnostics,
        export_diagnostics,
        visual_session,
        cancellation,
    };
    render_sequence_frame_into(
        timeline,
        &mut render_context,
        &timeline.sequence,
        timeline_frame,
        Resolution { width, height },
        color_context,
        SequenceRenderTarget::Resident(&mut output),
    )?;
    output.ok_or_else(|| {
        "resident export root produced no GPU output (empty-frame lowering unavailable)".to_owned()
    })
}

enum SequenceRenderTarget<'a> {
    Working(&'a mut Option<CpuColorFrame>),
    Deliverable(&'a mut Vec<u8>),
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos")),
        expect(
            dead_code,
            reason = "Resident encode admission requires a native same-device adapter."
        )
    )]
    Resident(&'a mut Option<GpuResidentEncoderInputLease>),
}

impl SequenceRenderTarget<'_> {
    fn reborrow(&mut self) -> SequenceRenderTarget<'_> {
        match self {
            Self::Working(frame) => SequenceRenderTarget::Working(frame),
            Self::Deliverable(frame) => SequenceRenderTarget::Deliverable(frame),
            Self::Resident(frame) => SequenceRenderTarget::Resident(frame),
        }
    }
}

#[derive(Clone)]
struct PreparedExportTemporalLayer {
    frame: CpuColorFrame,
    source_resolution: Resolution,
    source_to_display_affine: [f32; 6],
}

enum ResolvedExportTransitionInput {
    Transparent,
    Decoded(Arc<DecodedVideoLayer>),
    Nested(CpuColorFrame),
    BasicTitle(ResolvedExportTitle),
    SolidColor,
    Temporal(PreparedExportTemporalLayer),
}

struct ResolvedExportTitle {
    frame: CpuColorFrame,
    transform: [f32; 6],
    // None only for already-executed complete temporal work, whose graph is
    // replaced by identity before this producer result is composited.
    source_geometry: Option<mondrian_renderer::BasicTitleRasterMetadata>,
}

struct ExportVisualRenderSession {
    title_rasterizer: BasicTitleRasterizer,
    decode_context: PreviewDecodeSessionContext,
    grain_calibration: grain_calibration::ExportGrainCalibrationCache,
    temporal_working_sources: ExportTemporalWorkingSources,
    prepared_visual: PreparedTimelineVisualSnapshot,
    title_assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
    #[cfg(test)]
    reference_visual_programs: Option<PreparedVisualProgramCache>,
    #[cfg(test)]
    reference_programs_by_sequence: HashMap<SequenceId, Arc<PreparedVisualProgram>>,
    composite_scratch: TimelineCompositeScratch,
    gpu_output: ExportGpuExecutionRuntime,
    heterogeneous_route_contracts: Vec<ExportHeterogeneousRouteContract>,
    visual_diagnostics: ExportJobVisualDiagnostics,
    resource_policy: service::ExportExecutionResourcePolicy,
    effect_execution_generation: u64,
    route_contracts_sealed: bool,
    direct_cpu_range: bool,
    clean_plate: clean_plate::Session,
    frozen_auxiliary: auxiliary::FrozenFrames,
    displaced_gpu: displacement::ResidentFrames,
    displacement_stack: Vec<displacement::Stage>,
    // Detached stage inputs have a new instance path. Keep the scheduling
    // constraint on their shared owner until the entire Map node returns.
    scheduling_displacement_map: bool,
}

impl ExportVisualRenderSession {
    fn cpu_media_decode_limit(&self, canvas: Resolution) -> Option<Resolution> {
        // Ordered Preview and Export run the same complete-image graph on the
        // original media grid. Canvas projection follows Effect execution.
        (!self.composite_scratch.has_sequential_render()).then_some(canvas)
    }

    fn for_execution_generation(
        effect_execution_generation: u64,
        resource_policy: service::ExportExecutionResourcePolicy,
        prepared_visual: &PreparedTimelineVisualSnapshot,
    ) -> Result<Self, String> {
        Self::for_execution_generation_with_resources(
            effect_execution_generation,
            resource_policy,
            prepared_visual,
            Default::default(),
        )
    }

    fn for_execution_generation_with_resources(
        effect_execution_generation: u64,
        resource_policy: service::ExportExecutionResourcePolicy,
        prepared_visual: &PreparedTimelineVisualSnapshot,
        resources: mondrian_media::PreviewDecodeWorkerResources,
    ) -> Result<Self, String> {
        let program_count = prepared_visual.program_count();
        let retained_bytes = prepared_visual.retained_bytes();
        if program_count > resource_policy.visual_program_entries
            || retained_bytes > resource_policy.visual_program_bytes
        {
            return Err(format!(
                "prepared export visual closure exceeds its frozen grant: programs={program_count}/{} logical_bytes={retained_bytes}/{}",
                resource_policy.visual_program_entries,
                resource_policy.visual_program_bytes
            ));
        }
        let mut composite_scratch = TimelineCompositeScratch::default();
        composite_scratch.reconfigure_effect_execution(EffectExecutionSessionConfig {
            max_cache_entries: resource_policy.effect_cache_entries,
            max_cache_bytes: resource_policy.effect_cache_bytes,
            max_working_bytes: resource_policy.effect_working_bytes,
            max_gpu_plan_entries: resource_policy.effect_gpu_plan_entries,
            max_gpu_plan_bytes: resource_policy.effect_gpu_plan_bytes,
            max_processor_instances: resource_policy.effect_processor_instances,
            max_processor_bytes: resource_policy.effect_processor_bytes,
        });
        composite_scratch.reconfigure_cpu_working_set(resource_policy.cpu_composite_working_set);
        composite_scratch.reconfigure_cpu_execution(resource_policy.cpu_visual_execution);
        composite_scratch.reconfigure_color_execution(resource_policy.cpu_color_processor_capacity);
        let mut gpu_output = ExportGpuExecutionRuntime::default();
        gpu_output.configure(resource_policy);
        gpu_output.begin_attempt(effect_execution_generation);
        let title_fonts = prepared_visual.title_fonts().ok_or_else(|| {
            "immutable export Basic Title font dependency closure is unavailable".to_owned()
        })?;
        if title_fonts.retained_bytes() > resource_policy.title_font_bytes {
            return Err(format!(
                "prepared Basic Title font closure exceeds its frozen grant: bytes={}/{}",
                title_fonts.retained_bytes(),
                resource_policy.title_font_bytes
            ));
        }
        Ok(Self {
            title_rasterizer: BasicTitleRasterizer::with_prepared_font_set(
                resource_policy.title_cache_entries,
                resource_policy.title_cache_bytes,
                title_fonts,
            )
            .map_err(|error| format!("failed to load frozen Basic Title font closure: {error}"))?,
            decode_context: PreviewDecodeSessionContext::bootstrap()
                .with_worker_resources(resources)
                .with_decoder_thread_limit(resource_policy.visual_decoder_threads_per_session)
                .build(),
            grain_calibration: grain_calibration::ExportGrainCalibrationCache::new(
                resource_policy.effect_cache_entries,
            ),
            temporal_working_sources: ExportTemporalWorkingSources {
                max_bytes: resource_policy.temporal_working_source_bytes,
                retained: VecDeque::new(),
            },
            prepared_visual: prepared_visual.clone(),
            title_assets: None,
            #[cfg(test)]
            reference_visual_programs: None,
            #[cfg(test)]
            reference_programs_by_sequence: HashMap::new(),
            composite_scratch,
            gpu_output,
            heterogeneous_route_contracts: Vec::new(),
            visual_diagnostics: ExportJobVisualDiagnostics::default(),
            resource_policy,
            effect_execution_generation,
            route_contracts_sealed: false,
            direct_cpu_range: false,
            clean_plate: clean_plate::Session::default(),
            frozen_auxiliary: auxiliary::FrozenFrames::new(),
            displaced_gpu: displacement::ResidentFrames::new(),
            displacement_stack: Vec::new(),
            scheduling_displacement_map: false,
        })
    }

    fn active_adapter_identity(
        &mut self,
    ) -> Option<crate::hardware_encoding::ActiveGraphicsAdapterIdentity> {
        self.gpu_output
            .active_adapter_identity(self.resource_policy.opportunistic_gpu_acceleration)
    }

    #[cfg(test)]
    fn for_reference_generation(
        effect_execution_generation: u64,
        resource_policy: service::ExportExecutionResourcePolicy,
    ) -> Self {
        let sequence = mondrian_timeline::sequence::Sequence::new("export visual test reference");
        let prepared = crate::prepare_timeline_export_dependencies(
            &sequence,
            &[],
            TimelineExportRange::EntireSequence,
            false,
        )
        .expect("prepare Export test reference Program");
        let mut prepared_visual = prepared.execution_snapshot().visual().clone();
        prepared_visual
            .install_title_fonts(mondrian_renderer::PreparedBasicTitleFontSet::default())
            .expect("seal empty Export test title-font closure");
        let mut session = Self::for_execution_generation(
            effect_execution_generation,
            resource_policy,
            &prepared_visual,
        )
        .expect("admit Export test reference Program");
        session.reference_visual_programs = Some(PreparedVisualProgramCache::with_config(
            PreparedVisualProgramCacheConfig::new(
                resource_policy.visual_program_entries,
                resource_policy.visual_program_bytes,
            )
            .with_lut_cache(mondrian_effects::LutPreparationCacheConfig::new(
                resource_policy.lut_cache_entries,
                resource_policy.lut_cache_bytes,
            )),
        ));
        session
    }

    fn for_timeline(
        effect_execution_generation: u64,
        resource_policy: service::ExportExecutionResourcePolicy,
        timeline: &TimelineExportSnapshot,
    ) -> Result<Self, String> {
        if let Some(prepared_visual) =
            timeline.prepared_execution().map(|execution| execution.visual())
        {
            let admitted_visual = if prepared_visual.title_fonts().is_none() {
                let mut candidate = prepared_visual.clone();
                candidate
                    .freeze_title_fonts(resource_policy.title_font_bytes)
                    .map_err(|error| error.to_string())?;
                Some(candidate)
            } else {
                None
            };
            return Self::for_execution_generation(
                effect_execution_generation,
                resource_policy,
                admitted_visual.as_ref().unwrap_or(prepared_visual),
            );
        }
        #[cfg(test)]
        {
            Ok(Self::for_reference_generation(
                effect_execution_generation,
                resource_policy,
            ))
        }
        #[cfg(not(test))]
        {
            Err("immutable export visual execution snapshot is unavailable".to_owned())
        }
    }

    /// Release every decoder Session owned by this exact export job.
    ///
    /// Export never borrows the media convenience thread-local. A job-local
    /// context travels through every prepared root, child, Transition, and
    /// temporal materialization and is retired before the executor returns to
    /// terminal publication.
    fn release_decode_sessions(&mut self) -> Result<(), String> {
        self.gpu_output
            .finish_native_sources_until(Instant::now() + EXPORT_GPU_READBACK_TIMEOUT)?;
        self.decode_context.clear();
        if !self.decode_context.native_outputs_released() {
            return Err(
                "Export decode outputs remain retained after native sampling shutdown".to_owned(),
            );
        }
        self.visual_diagnostics.native_source_consuming_shutdown = true;
        Ok(())
    }

    fn record_native_source_execution(&mut self, source: &GpuVisualFrameSource) {
        let GpuVisualFrameSource::Native { frame, .. } = source else {
            return;
        };
        let diagnostics = &mut self.visual_diagnostics;
        diagnostics.gpu_visual_native_sources =
            diagnostics.gpu_visual_native_sources.saturating_add(1);
        let counter = match frame.diagnostics.hardware_decode_observed {
            Some(true) => &mut diagnostics.gpu_visual_native_hardware_sources,
            Some(false) => &mut diagnostics.gpu_visual_native_software_sources,
            None => &mut diagnostics.gpu_visual_native_unobserved_sources,
        };
        *counter = counter.saturating_add(1);
    }

    fn visual_diagnostics(&self) -> ExportJobVisualDiagnostics {
        self.visual_diagnostics
    }

    fn prepare_program(
        &mut self,
        sequence: &mondrian_timeline::sequence::Sequence,
    ) -> Result<Arc<PreparedVisualProgram>, String> {
        if let Some(program) = self.prepared_visual.program(sequence.id, sequence.revision) {
            return Ok(program);
        }
        #[cfg(test)]
        if let Some(programs) = self.reference_visual_programs.as_mut() {
            let program = programs.prepare(sequence).map_err(|error| error.to_string())?;
            self.reference_programs_by_sequence.insert(sequence.id, Arc::clone(&program));
            return Ok(program);
        }
        Err(format!(
            "Sequence {} revision {:?} was not captured by the immutable export visual snapshot",
            sequence.id, sequence.revision
        ))
    }

    fn materialization_contract_for_sequence(
        &self,
        sequence_id: SequenceId,
    ) -> Result<PreparedVisualMaterializationContract, String> {
        if let Some(program) = self.prepared_visual.program_by_id(sequence_id) {
            return Ok(program.materialization_contract());
        }
        #[cfg(test)]
        if let Some(program) = self.reference_programs_by_sequence.get(&sequence_id) {
            return Ok(program.materialization_contract());
        }
        Err(format!(
            "Sequence {sequence_id} has no frozen visual materialization contract"
        ))
    }

    #[cfg(test)]
    fn prepare_reference_range(
        &mut self,
        root: &mondrian_timeline::sequence::Sequence,
        sequences: &[mondrian_timeline::sequence::Sequence],
        range: TimelineRenderRange,
    ) -> Result<(), String> {
        if self.reference_visual_programs.is_none() {
            return Ok(());
        }
        let start_frame = range
            .source_start
            .to_frame_position(range.sequence_frame_rate, FrameRounding::Floor)
            .map_err(|error| error.to_string())?
            .frame;
        let end_frame_exclusive = range
            .time_range()?
            .end()
            .map_err(|error| error.to_string())?
            .to_frame_position(range.sequence_frame_rate, FrameRounding::Ceil)
            .map_err(|error| error.to_string())?
            .frame;
        let dependencies = crate::prepare_timeline_export_dependencies(
            root,
            sequences,
            TimelineExportRange::WorkArea { start_frame, end_frame_exclusive },
            false,
        )
        .map_err(|error| error.to_string())?;
        self.prepared_visual = dependencies.execution_snapshot().visual().clone();
        self.reference_programs_by_sequence.clear();
        Ok(())
    }
}

#[cfg(test)]
impl Default for ExportVisualRenderSession {
    fn default() -> Self {
        Self::for_reference_generation(0, service::ExportExecutionResourcePolicy::default())
    }
}

impl Drop for ExportVisualRenderSession {
    fn drop(&mut self) {
        if let Err(error) = self.release_decode_sessions() {
            tracing::error!(%error, "Export native source ownership did not close cleanly");
        }
    }
}

/// Frame-scoped execution dependencies shared by root, nested, and Transition
/// rendering.
///
/// The admitted physical media/color facts and alpha policy are immutable for
/// one frame. Raw Sequence snapshots remain outside this materialization
/// context at the closure-preparation Seam. Mutable diagnostics and the
/// job-owned visual Session travel through the renderer-owned prepared closure,
/// so nested Sequences cannot create a parallel semantic evaluator.
struct ExportFrameRenderContext<'a> {
    media: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
    color_environment: &'a mondrian_core::ProjectColorEnvironment,
    alpha_mode: ExportAlphaMode,
    delivery_pixels: ExportDeliveryPixelContract,
    input_color_counts: Option<&'a mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&'a mut RenderColorStageDiagnostics>,
    composite_diagnostics: Option<&'a mut TimelineCompositeDiagnostics>,
    export_diagnostics: Option<&'a mut ExportJobColorDiagnostics>,
    visual_session: &'a mut ExportVisualRenderSession,
    cancellation: &'a ExecutionCancellationToken,
}

/// Complete identity of one decoded-and-transformed media layer.
///
/// This key is cache authority, not a diagnostic fingerprint. It therefore
/// retains every exact input that can change either the decoded source sample
/// or the source-to-working result and relies on `Eq` to resolve ordinary
/// `HashMap` hash collisions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExportDecodeCacheKey {
    asset_id: AssetId,
    // A data texture can have the same interpretation on the primary GPU
    // path and as a CPU-resolved input, but the allocations are not interchangeable.
    route: ExportDecodedSourceRoute,
    source_path: PathBuf,
    source_fingerprint: MediaFileFingerprint,
    video_stream_index: u32,
    source_sample: mondrian_core::SourceSampleTarget,
    source_contract: PreviewSourceColorContract,
    alpha_interpretation: AlphaInterpretation,
    preparation_intent: SourceFramePreparationIntent,
    decode_resolution: Resolution,
    source_resolution: Resolution,
    picture_geometry: ResolvedPictureGeometry,
    camera_raw: Option<mondrian_media::CameraRawDecodeIntent>,
}

impl ExportDecodeCacheKey {
    fn new(
        request: &ExportVideoLayerDecodeRequest<'_>,
        route: ExportDecodedSourceRoute,
    ) -> Result<Self, String> {
        let asset_id = request.asset_id;
        let dependency = request.dependency;
        if !dependency.source_fingerprint.authorizes_reuse() {
            return Err(format!(
                "asset={} path={} cannot enter the export decode cache because its admitted source revision evidence is incomplete",
                asset_id,
                dependency.path.display()
            ));
        }
        let video_stream_index = dependency.video_stream_index.ok_or_else(|| {
            format!(
                "asset={} path={} cannot enter the export decode cache because no physical video stream was frozen",
                asset_id,
                dependency.path.display()
            )
        })?;
        let camera_raw = dependency
            .source_video_stream
            .as_ref()
            .and_then(|stream| stream.camera_raw.as_ref())
            .map(|raw| {
                mondrian_media::CameraRawDecodeIntent::new(
                    raw.adapter,
                    dependency.interpretation.camera_raw,
                )
                .map_err(|error| {
                    format!(
                        "asset={} path={} invalid camera RAW export contract: {error}",
                        asset_id,
                        dependency.path.display()
                    )
                })
            })
            .transpose()?;
        Ok(Self {
            asset_id,
            source_path: dependency.path.clone(),
            source_fingerprint: dependency.source_fingerprint,
            video_stream_index,
            route,
            source_sample: request.source_sample,
            source_contract: request.source_color,
            alpha_interpretation: request.alpha_interpretation,
            preparation_intent: request.preparation_intent.clone(),
            decode_resolution: request.decode_resolution,
            source_resolution: request.source_resolution,
            picture_geometry: request.picture_geometry,
            camera_raw,
        })
    }
}

/// Collect input color-resolution source counts for one export timeline frame.
///
/// This iterates the same renderer-owned prepared closure as Timeline export,
/// including each child's bound Program color context. It is the export-side
/// diagnostic counterpart to Preview's per-frame source counters.
pub fn export_input_color_resolution_counts_for_frame(
    timeline: &TimelineExportSnapshot,
    timeline_frame: i64,
) -> Result<InputColorResolutionSourceCounts, String> {
    let cancellation = ExecutionCancellationToken::new();
    let mut visual_session = ExportVisualRenderSession::for_timeline(
        0,
        service::ExportExecutionResourcePolicy::default(),
        timeline,
    )?;
    let color_context = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .map_err(|error| format!("invalid root Program color context: {error}"))?;
    let closure = prepare_export_visual_frame_closure(
        timeline,
        &mut visual_session,
        &cancellation,
        &timeline.sequence,
        FramePosition::new(timeline_frame, timeline.sequence.time_base()),
        timeline.sequence.settings.resolution,
        color_context,
        TimelineVisualExecutionIntent::Export,
        None,
        None,
    )?;
    let mut counts = InputColorResolutionSourceCounts::default();
    for node in closure.nodes() {
        let color_context = node.color_context();
        for element in &node.evaluation().plan().elements {
            match element {
                TimelineRenderPlanElement::Media(media) => {
                    record_export_media_input_color_count(
                        timeline,
                        media,
                        color_context,
                        &mut counts,
                    )?;
                }
                TimelineRenderPlanElement::CrossDissolve(transition) => {
                    if let TimelineTransitionInputPlan::Media(media) = &transition.left {
                        record_export_media_input_color_count(
                            timeline,
                            media,
                            color_context,
                            &mut counts,
                        )?;
                    }
                    if let TimelineTransitionInputPlan::Media(media) = &transition.right {
                        record_export_media_input_color_count(
                            timeline,
                            media,
                            color_context,
                            &mut counts,
                        )?;
                    }
                }
                TimelineRenderPlanElement::Adjustment(_)
                | TimelineRenderPlanElement::TimelineGrade(_)
                | TimelineRenderPlanElement::SolidColor(_)
                | TimelineRenderPlanElement::BasicTitle(_)
                | TimelineRenderPlanElement::NestedSequence(_)
                | TimelineRenderPlanElement::RegisteredTransition(_) => {}
            }
        }
    }
    Ok(counts)
}

/// Collect timeline composite color-path diagnostics for one export frame.
///
/// This executes the same frame render path used by export jobs and is intended
/// for preview/export parity tests, telemetry probes, and performance budgets.
pub fn export_composite_diagnostics_for_frame(
    timeline: &TimelineExportSnapshot,
    timeline_frame: i64,
    width: u32,
    height: u32,
) -> Result<TimelineCompositeDiagnostics, String> {
    let mut canvas = Vec::new();
    let mut composite_diagnostics = TimelineCompositeDiagnostics::default();
    render_timeline_frame_into(
        timeline,
        timeline_frame,
        width,
        height,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        Some(&mut composite_diagnostics),
        None,
    )?;
    Ok(composite_diagnostics)
}

/// Collect renderer color-stage scheduling diagnostics for one export frame.
///
/// This executes the same frame render path used by export jobs and records the
/// actual input, nested, and final output stage executions.
pub fn export_color_stage_diagnostics_for_frame(
    timeline: &TimelineExportSnapshot,
    timeline_frame: i64,
    width: u32,
    height: u32,
) -> Result<RenderColorStageDiagnostics, String> {
    let mut canvas = Vec::new();
    let mut stage_diagnostics = RenderColorStageDiagnostics::default();
    render_timeline_frame_into(
        timeline,
        timeline_frame,
        width,
        height,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        Some(&mut stage_diagnostics),
        None,
        None,
    )?;
    Ok(stage_diagnostics)
}

/// Immutable media diagnostics selected by the exact export range.
///
/// This set is frozen beside the exact prepared visual Programs rather than
/// reconstructed from the author model or live Effect registry.
#[derive(Debug, Clone)]
pub struct ExportMediaDiagnosticSet {
    /// Stable, deduplicated file-backed media identities that may contribute.
    pub asset_ids: Arc<[AssetId]>,
    /// Frozen aggregate consumed by both delivery validation and job reports.
    pub issue_summary: VideoColorDiagnosticIssueAggregate,
}

/// Prepare selected-range media diagnostics without enumerating program frames.
pub fn export_media_diagnostic_set(
    timeline: &TimelineExportSnapshot,
) -> Result<ExportMediaDiagnosticSet, String> {
    let prepared = timeline
        .prepared_execution()
        .map(|execution| execution.visual())
        .ok_or_else(|| "immutable export visual execution snapshot is unavailable".to_owned())?;
    let asset_ids = prepared.media_asset_ids().iter().copied().collect::<Vec<_>>();
    let mut issue_summary = VideoColorDiagnosticIssueAggregate::default();
    for asset_id in &asset_ids {
        if let Some(diagnostic) = timeline
            .media
            .get(asset_id)
            .and_then(|dependency| dependency.color_diagnostic.as_ref())
        {
            issue_summary.observe(diagnostic);
        }
    }
    Ok(ExportMediaDiagnosticSet { asset_ids: Arc::from(asset_ids), issue_summary })
}

fn record_export_media_input_color_count(
    timeline: &TimelineExportSnapshot,
    media: &TimelineMediaPlan,
    color_context: &ProgramColorContext,
    counts: &mut InputColorResolutionSourceCounts,
) -> Result<(), String> {
    let dependency = timeline
        .media
        .get(&media.asset_id)
        .ok_or_else(|| format!("导出快照缺少素材依赖: {}", media.asset_id))?;
    let resolution = color_context.missing_metadata_policy().resolve_asset_input_decision(
        media.color_space_override,
        dependency.interpretation,
        dependency
            .color_diagnostic
            .as_ref()
            .and_then(mondrian_media::VideoColorDiagnostic::executable_color_space),
        color_context.working_color_space(),
    );
    counts.record(resolution.source);
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct PreparedExportNode {
    heterogeneous: Vec<PreparedExportHeterogeneousElement>,
    planes: data_planes::Plan,
}

type PreparedExportVisualClosure = PreparedVisualFrameClosure<PreparedExportNode>;

enum PreparedExportVisualOutput {
    Root,
    NestedCpu(CpuColorFrame),
    NestedGpu(GpuColorFrameHandle),
    EffectInputGpu(GpuColorFrameHandle, mondrian_core::ImageSampling),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportPreparedVisualMode {
    Cpu,
    Gpu,
}

#[derive(Debug, thiserror::Error)]
enum ExportPreparedVisualError {
    #[error("{0}")]
    Execution(String),
    #[error("Export GPU temporal picture refused: {0}")]
    TemporalPictureRefused(String),
    #[error("Export GPU spatial chain refused at {width}x{height}: {reason:?}")]
    SpatialChainRefused {
        width: u32,
        height: u32,
        reason: SpatialChainChoiceReason,
    },
}

impl From<String> for ExportPreparedVisualError {
    fn from(message: String) -> Self {
        Self::Execution(message)
    }
}

type ExportNodeInputs<'a> =
    PreparedVisualExecutionNodeInputs<'a, PreparedExportNode, PreparedExportVisualOutput>;

struct ExportPreparedVisualAdapter<'context, 'resources, 'target> {
    context: &'context mut ExportFrameRenderContext<'resources>,
    timeline: &'context TimelineExportSnapshot,
    root_target: Option<SequenceRenderTarget<'target>>,
    mode: ExportPreparedVisualMode,
}

impl PreparedVisualExecutionAdapter<PreparedExportNode>
    for ExportPreparedVisualAdapter<'_, '_, '_>
{
    type Output = PreparedExportVisualOutput;
    type Error = ExportPreparedVisualError;

    fn materialize_node(
        &mut self,
        inputs: ExportNodeInputs<'_>,
    ) -> Result<Self::Output, Self::Error> {
        // Scheduling pixels decide exact sample times. Even a CPU visual
        // node normally permits independent temporal GPU readbacks, so an
        // adapter mode alone cannot define this boundary.
        let inherited = self.context.visual_session.scheduling_displacement_map;
        if !inherited && !displacement::is_map_subtree(&inputs) {
            return self.materialize_bound_node(inputs);
        }
        if !inputs.node().evaluation().payload().heterogeneous.is_empty() {
            return Err("displacement Map requires a CPU-readable source graph".to_owned().into());
        }
        let saved = std::mem::replace(&mut self.mode, ExportPreparedVisualMode::Cpu);
        self.context.visual_session.scheduling_displacement_map = true;
        let result = self.materialize_bound_node(inputs);
        self.context.visual_session.scheduling_displacement_map = inherited;
        self.mode = saved;
        result
    }
}

impl ExportPreparedVisualAdapter<'_, '_, '_> {
    fn materialize_bound_node(
        &mut self,
        inputs: ExportNodeInputs<'_>,
    ) -> Result<PreparedExportVisualOutput, ExportPreparedVisualError> {
        let planes = &inputs.node().evaluation().payload().planes;
        let displaced = displacement::required(inputs.node());
        let reduce = inputs.node().auxiliary_visual_sources().iter().any(|(_, source)| {
            matches!(
                source,
                mondrian_renderer::PreparedAuxiliaryVisualSource::CleanPlate(_)
            )
        });
        if !reduce && !displaced && planes.retained_bytes == 0 {
            return self.render_node(inputs);
        }
        let (mut frames, plates) = if reduce {
            clean_plate::reduce_node(self.timeline, self.context, &inputs, self.mode)?
        } else {
            (auxiliary::FrozenFrames::new(), 0)
        };
        if planes.retained_bytes > 0 {
            let required = inputs
                .closure()
                .conservative_cpu_materialization_active_bytes()
                .map_err(|error| error.to_string())?
                .checked_add(plates)
                .and_then(|bytes| bytes.checked_add(planes.peak_bytes))
                .ok_or_else(|| "native plane and reduction working set overflow".to_owned())?;
            self.context
                .visual_session
                .composite_scratch
                .admit_cpu_active_working_set(required, TimelineCpuCompositePrecision::Float32)
                .map_err(|error| format!("export native plane working set: {error}"))?;
            planes.materialize(
                &mut frames,
                inputs.node().color_context().working_color_space(),
                self.context.cancellation,
            )?;
        }
        let reserved = plates
            .checked_add(planes.retained_bytes)
            .ok_or_else(|| "export frozen auxiliary size overflow".to_owned())?;
        let (resident, reserved) = if displaced {
            displacement::materialize(
                self.timeline,
                self.context,
                &inputs,
                self.mode,
                &mut frames,
                reserved,
            )?
        } else {
            (displacement::ResidentFrames::new(), reserved)
        };
        let saved_gpu = std::mem::replace(&mut self.context.visual_session.displaced_gpu, resident);
        let previous = std::mem::replace(&mut self.context.visual_session.frozen_auxiliary, frames);
        let result = auxiliary::with_cpu_reservation(self.context, reserved, |context| {
            let mut adapter = ExportPreparedVisualAdapter {
                context,
                timeline: self.timeline,
                root_target: self.root_target.take(),
                mode: self.mode,
            };
            let result = adapter.render_node(inputs);
            self.root_target = adapter.root_target;
            result
        });
        self.context.visual_session.displaced_gpu = saved_gpu;
        self.context.visual_session.frozen_auxiliary = previous;
        result
    }

    /// Deduct the directories once around the entire execution, including
    /// detached children, before the normal per-node pixel reservations.
    fn execute(
        &mut self,
        closure: &PreparedExportVisualClosure,
    ) -> Result<PreparedExportVisualOutput, PreparedVisualExecutionError<ExportPreparedVisualError>>
    {
        let bytes = data_planes::catalog_bytes(closure).map_err(|error| {
            PreparedVisualExecutionError::Adapter(ExportPreparedVisualError::Execution(error))
        })?;
        if bytes == 0 {
            return execute_prepared_visual_closure(closure, self);
        }
        auxiliary::with_cpu_reservation(self.context, bytes, |context| {
            let mut adapter = ExportPreparedVisualAdapter {
                context,
                timeline: self.timeline,
                root_target: self.root_target.take(),
                mode: self.mode,
            };
            let result = execute_prepared_visual_closure(closure, &mut adapter);
            self.root_target = adapter.root_target;
            Ok(result)
        })
        .map_err(PreparedVisualExecutionError::Adapter)?
    }

    fn render_node(
        &mut self,
        inputs: ExportNodeInputs<'_>,
    ) -> Result<PreparedExportVisualOutput, ExportPreparedVisualError> {
        if inputs.is_root()
            && self.root_target.is_none()
            && self.mode == ExportPreparedVisualMode::Gpu
            && inputs.node().clip_effect_input().is_some()
        {
            let (frame, sampling) = render_prepared_visual_node_gpu(self.context, &inputs, false)?;
            let sampling = sampling.ok_or("detached GPU stage input lost sampling".to_owned())?;
            return Ok(PreparedExportVisualOutput::EffectInputGpu(frame, sampling));
        }
        if inputs.is_root() {
            let target = self
                .root_target
                .take()
                .ok_or_else(|| "prepared export root target was already consumed".to_owned())?;
            match self.mode {
                ExportPreparedVisualMode::Cpu => {
                    render_prepared_visual_node_into(self.context, &inputs, target)?;
                }
                ExportPreparedVisualMode::Gpu => {
                    render_prepared_visual_node_gpu_into(self.context, &inputs, target)?;
                }
            }
            return Ok(PreparedExportVisualOutput::Root);
        }

        let parent_working = inputs
            .inbound_binding()
            .map(|binding| binding.parent_working_color_space())
            .or_else(|| {
                let (parent, _) = inputs.inbound_auxiliary()?;
                inputs
                    .closure()
                    .node(parent)
                    .map(|node| node.color_context().working_color_space())
            })
            .ok_or_else(|| {
                format!(
                    "prepared export nested node {} has no inbound binding",
                    inputs.node().id().index()
                )
            })?;
        if self.mode == ExportPreparedVisualMode::Gpu {
            let (output, source_sampling) =
                render_prepared_visual_node_gpu(self.context, &inputs, false)?;
            if let Some(sampling) = source_sampling {
                return Ok(PreparedExportVisualOutput::EffectInputGpu(output, sampling));
            }
            let (output, stage_diagnostics) =
                self.context.visual_session.gpu_output.convert_gpu_working_frame(
                    &output,
                    parent_working,
                    inputs.node().color_context().engine().clone(),
                    self.context.cancellation,
                )?;
            if let Some(diagnostics) = self.context.stage_diagnostics.as_deref_mut() {
                diagnostics.accumulate(stage_diagnostics);
            }
            return Ok(PreparedExportVisualOutput::NestedGpu(output));
        }

        let mut output = None;
        render_prepared_visual_node_into(
            self.context,
            &inputs,
            SequenceRenderTarget::Working(&mut output),
        )?;
        let mut frame = output.ok_or_else(|| {
            format!(
                "nested sequence produced no working frame: {}",
                inputs.node().sequence_id()
            )
        })?;
        if frame.descriptor().color_space.working() != Some(parent_working) {
            let converted = WorkingColorModule::execute_cpu(
                &frame,
                parent_working,
                inputs.node().color_context().engine().clone(),
                self.context.visual_session.composite_scratch.color_execution_mut(),
            )
            .map_err(|error| format!("nested working-space transform failed: {error}"))?;
            if let Some(diagnostics) = self.context.stage_diagnostics.as_deref_mut() {
                diagnostics.accumulate(converted.stage_diagnostics());
            }
            frame = converted.into_frame();
        }
        Ok(PreparedExportVisualOutput::NestedCpu(frame))
    }
}

fn prepared_export_nested_output<'a>(
    inputs: &'a ExportNodeInputs<'_>,
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
) -> Result<&'a CpuColorFrame, String> {
    match inputs.nested_output(placement, sample) {
        Some(PreparedExportVisualOutput::NestedCpu(frame)) => Ok(frame),
        Some(PreparedExportVisualOutput::NestedGpu(_)) => Err(format!(
            "prepared export child for Clip {} returned a GPU output to the CPU Adapter",
            placement.clip_id
        )),
        Some(PreparedExportVisualOutput::EffectInputGpu(..)) => {
            Err("ordinary nested CPU binding resolved an Effect input".into())
        }
        Some(PreparedExportVisualOutput::Root) => Err(format!(
            "prepared export child for Clip {} returned the root output",
            placement.clip_id
        )),
        None => Err(format!(
            "prepared export child output is unavailable for Clip {} ({sample:?})",
            placement.clip_id
        )),
    }
}

fn prepared_export_nested_gpu_output(
    inputs: &ExportNodeInputs<'_>,
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
) -> Result<GpuColorFrameHandle, String> {
    match inputs.nested_output(placement, sample) {
        Some(PreparedExportVisualOutput::NestedGpu(frame)) => Ok(frame.clone()),
        Some(PreparedExportVisualOutput::EffectInputGpu(..)) => {
            Err("ordinary nested GPU binding resolved an Effect input".into())
        }
        Some(PreparedExportVisualOutput::NestedCpu(_)) => Err(format!(
            "prepared export child for Clip {} returned a CPU output to the GPU Adapter",
            placement.clip_id
        )),
        Some(PreparedExportVisualOutput::Root) => Err(format!(
            "prepared export child for Clip {} returned the root output",
            placement.clip_id
        )),
        None => Err(format!(
            "prepared export child GPU output is unavailable for Clip {} ({sample:?})",
            placement.clip_id
        )),
    }
}

fn export_visual_node(
    closure: &PreparedExportVisualClosure,
    node_id: PreparedVisualFrameNodeId,
) -> Result<&PreparedVisualFrameNode<PreparedExportNode>, String> {
    closure.node(node_id).ok_or_else(|| {
        format!(
            "prepared export visual closure references missing node {}",
            node_id.index()
        )
    })
}

fn export_nested_child(
    closure: &PreparedExportVisualClosure,
    parent_id: PreparedVisualFrameNodeId,
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
) -> Result<PreparedVisualFrameNodeId, String> {
    export_visual_node(closure, parent_id)?
        .nested_child(placement, sample)
        .ok_or_else(|| {
            format!(
                "prepared export visual closure has no {sample:?} child binding for Clip {}",
                placement.clip_id
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn prepare_export_visual_frame_closure(
    timeline: &TimelineExportSnapshot,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
    root_sequence: &mondrian_timeline::sequence::Sequence,
    root_position: FramePosition,
    root_resolution: Resolution,
    root_color_context: ProgramColorContext,
    intent: TimelineVisualExecutionIntent,
    clip_input: Option<&PreparedClipEffectInputSample>,
    sequential: Option<&mut mondrian_effects::EffectSequentialRenderPreflight>,
) -> Result<PreparedExportVisualClosure, String> {
    let request = PreparedVisualFrameClosureRequest {
        root_sequence,
        sequences: &timeline.sequences,
        root_position,
        root_resolution,
        root_color_context,
        child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
    };
    match prepare_export_picture(
        timeline,
        visual_session,
        cancellation,
        intent,
        sequential,
        ExportPictureTarget::Root(request, clip_input),
    )? {
        ExportPicture::Frame(closure) => Ok(closure),
        ExportPicture::Transparent(..) => Err("export root lost its frame closure".into()),
    }
}

enum ExportPictureTarget<'a> {
    Root(
        PreparedVisualFrameClosureRequest<'a>,
        Option<&'a PreparedClipEffectInputSample>,
    ),
    Simulation(&'a mondrian_renderer::SimulationVisualInput<'a, PreparedExportNode>),
}

enum ExportPicture {
    Frame(PreparedExportVisualClosure),
    Transparent(Resolution, mondrian_core::ImageSampling),
}

/// Original frames and detached history pictures share the same evaluator,
/// frozen media domains, title assets, grain binding and route admission.
fn prepare_export_picture(
    timeline: &TimelineExportSnapshot,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
    intent: TimelineVisualExecutionIntent,
    mut sequential: Option<&mut mondrian_effects::EffectSequentialRenderPreflight>,
    target: ExportPictureTarget<'_>,
) -> Result<ExportPicture, String> {
    let title_assets = Arc::clone(visual_session.title_assets.get_or_insert_with(|| {
        let mut assets: mondrian_core::TitleAssetMetadata = timeline
            .media
            .iter()
            .map(|(&id, source)| {
                let mut names = mondrian_core::TitleAssetNames::from_source(
                    source.source_asset_name.as_deref(),
                    &source.path,
                );
                if source.picture_source_extent
                    != Some(mondrian_timeline::PictureSourceExtent::Still)
                    && let Some(video) = &source.source_video_stream
                {
                    names.set_video_stream(video);
                }
                (id, names)
            })
            .collect();
        for (id, timecodes) in &timeline.sound_timecodes {
            assets
                .entry(*id)
                .or_insert_with(|| mondrian_core::TitleAssetNames::from_source(None, Path::new("")))
                .sound_timecodes
                .clone_from(timecodes);
        }
        Arc::new(assets)
    }));
    let visual_session = std::cell::RefCell::new(visual_session);
    let bind_program = |sequence: &mondrian_timeline::sequence::Sequence| {
        let program = visual_session.borrow_mut().prepare_program(sequence)?;
        PreparedVisualProgramBinding::checked(sequence, program).map_err(|error| error.to_string())
    };
    let mut catalogs = mondrian_renderer::native_plane::NativePlaneCatalogs::default();
    let evaluate = |program: &Arc<PreparedVisualProgram>,
                    invocation: PreparedVisualFrameInvocation<'_>| {
        if cancellation.is_canceled() {
            return Err("export visual execution canceled".to_owned());
        }
        let mut visual_session = visual_session.borrow_mut();
        let effect_execution_generation = visual_session.effect_execution_generation;
        let resolution = invocation.resolution;
        let _color_context = invocation.color_context;
        let extent = EffectFrameExtent::new(resolution.width, resolution.height);
        let request = TimelineFrameExecutionRequest::new(
            intent.evaluation_request(invocation.position),
            effect_execution_generation,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            cancellation.clone(),
        )
        .with_title_assets(Some(Arc::clone(&title_assets)));
        let ExportVisualRenderSession {
            composite_scratch: scratch,
            grain_calibration,
            decode_context,
            ..
        } = &mut **visual_session;
        let mut source = grain_calibration::CalibrationSourceContext {
            media_dependencies: &timeline.media,
            color_context: _color_context,
            decode_context,
            cancellation,
        };
        let bind =
            |media: &TimelineMediaPlan,
             time,
             graph,
             color_session: &mut mondrian_renderer::RenderCpuColorExecutionSession| {
                grain_calibration.bind_graph(
                    program,
                    media,
                    time,
                    graph,
                    &mut source,
                    color_session,
                )
            };
        let prepared_frame = match invocation.target {
            PreparedVisualFrameTarget::Sequence => {
                scratch.prepare_timeline_frame_execution_with_media_binding(program, request, bind)
            }
            PreparedVisualFrameTarget::AuxiliaryClip(sample) => scratch
                .prepare_auxiliary_clip_frame_execution_with_media_binding(
                    program, request, sample, bind,
                ),
            PreparedVisualFrameTarget::ClipEffectInput(input) => scratch
                .prepare_clip_effect_input_frame_execution_with_media_binding(
                    program, request, input, bind,
                ),
        }
        .map_err(|error| error.to_string())?;
        for batch in prepared_frame.batches() {
            if batch.graph().image_scale_requirement()
                == mondrian_effects::EffectImageScaleRequirement::Unit
                && !data_planes::uses_native(batch.graph())
            {
                return Err(format!(
                    "Unit-scale temporal export source materialization is unsupported for {:?}",
                    batch.placement()
                ));
            }
        }
        // The media decoder owns aspect-preserving output sizing. Bind its
        // selected plane before temporal demand expansion or byte admission;
        // the source resolver still validates every actual decoded sample.
        let prepared_frame = if prepared_frame.has_unbound_temporal_media() {
            prepared_frame
                .bind_temporal_media_image_domains(|input| {
                    export_temporal_media_image_domain(
                        &timeline.media,
                        input.media(),
                        resolution,
                        _color_context,
                    )
                })
                .map_err(|error| error.to_string())?
        } else {
            prepared_frame
        };
        let prepared_frame = {
            let session = &mut **visual_session;
            let scratch = &session.composite_scratch;
            let titles = &mut session.title_rasterizer;
            let mut checkpoint = || {
                cancellation
                    .is_canceled()
                    .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
            };
            let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
            prepared_frame
                .bind_temporal_title_images(_color_context.working_color_space(), |input| {
                    processor_sources::rasterize_title_wave(
                        titles,
                        input,
                        _color_context.working_color_space(),
                        &mut |bytes| {
                            scratch
                                .admit_cpu_active_working_set(
                                    bytes as u64,
                                    TimelineCpuCompositePrecision::Float32,
                                )
                                .map_err(|error| {
                                    mondrian_effects::EffectExecutionError::InputUnavailable {
                                        reason: error.to_string(),
                                    }
                                    .into()
                                })
                        },
                        &mut control,
                    )
                    .map_err(|error| {
                        mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                            clip_id: input.title().placement.clip_id,
                            reason: error.to_string(),
                        }
                    })
                })
                .map_err(|error| error.to_string())?
        };
        if prepared_frame.execution_plan().is_empty() {
            return Ok(PreparedVisualFrameEvaluation::new(
                prepared_frame,
                PreparedExportNode::default(),
            ));
        }
        let temporal_source_coverage_bytes = prepared_frame.source_coverage_bytes();
        visual_session
            .composite_scratch
            .admit_cpu_active_working_set(
                temporal_source_coverage_bytes,
                TimelineCpuCompositePrecision::Float32,
            )
            .map_err(|error| {
                format!(
                    "export temporal source coverage exceeds the CPU working-set grant: {error}"
                )
            })?;
        let effect_frame_plan = prepare_export_effect_frame_plan(
            program.as_ref(),
            prepared_frame.execution_plan(),
            resolution,
            &mut visual_session,
        )
        .map_err(|error| error.to_string())?;
        let (render_plan, mut heterogeneous) = effect_frame_plan.into_parts();
        for route in &mut heterogeneous {
            let original = &prepared_frame.execution_plan().elements[route.element_index];
            let (placement, graph) = match original {
                TimelineRenderPlanElement::Media(layer) => (layer.placement, &layer.effect_graph),
                TimelineRenderPlanElement::BasicTitle(layer) => {
                    (layer.placement, &layer.effect_graph)
                }
                TimelineRenderPlanElement::NestedSequence(layer) => {
                    (layer.placement, &layer.effect_graph)
                }
                TimelineRenderPlanElement::SolidColor(layer) => {
                    (layer.placement, &layer.effect_graph)
                }
                _ => return Err("heterogeneous source has no original Clip placement".into()),
            };
            if let Some(plan) = processor_sources::clip_input_plan(
                program,
                prepared_frame.request(),
                placement,
                graph,
            )? {
                route.route.bind_clip_input(plan);
            }
        }
        let prepared_frame = prepared_frame
            .try_with_execution_plan(render_plan)
            .map_err(|error| error.to_string())?;
        let planes = data_planes::Plan::prepare(
            prepared_frame.execution_plan(),
            prepared_frame.batches(),
            &timeline.media,
            &mut catalogs,
            &visual_session.composite_scratch,
        )?;
        Ok(PreparedVisualFrameEvaluation::new(
            prepared_frame,
            PreparedExportNode { heterogeneous, planes },
        ))
    };
    let closure = match target {
        ExportPictureTarget::Root(request, input) => match input {
            Some(input) => {
                prepare_bound_clip_effect_input_closure(request, input, bind_program, evaluate)
            }
            None => prepare_bound_visual_frame_closure_for_targets(request, bind_program, evaluate),
        }
        .map_err(|error| error.to_string())?,
        ExportPictureTarget::Simulation(input) => {
            use mondrian_renderer::PreparedSimulationPicture;
            let range = timeline
                .prepared_execution()
                .ok_or("simulation requires the frozen export source range")?
                .visual()
                .visual_range();
            match input.prepare(range, PreparedVisualChildCanvasPolicy::Authored, evaluate)? {
                PreparedSimulationPicture::Frame { closure, .. } => closure,
                PreparedSimulationPicture::Transparent { resolution, sampling, .. } => {
                    return Ok(ExportPicture::Transparent(resolution, sampling))
                }
                _ => return Err("export simulation could not prepare its visual source".into()),
            }
        }
    };
    if data_planes::catalog_bytes(&closure)? != catalogs.reserved_bytes() as u64 {
        return Err("export native plane catalog ownership changed during preparation".into());
    }
    drop(catalogs);
    auxiliary::validate_assets(&closure, &timeline.media)?;
    let visual_session = visual_session.into_inner();
    let scratch = &visual_session.composite_scratch;
    if closure
        .nodes()
        .iter()
        .any(|node| node.evaluation().payload().planes.retained_bytes != 0)
    {
        scratch
            .admit_cpu_active_working_set(
                data_planes::active_bytes(&closure)?,
                TimelineCpuCompositePrecision::Float32,
            )
            .map_err(|error| format!("export native plane preflight: {error}"))?;
    }
    for node in closure.nodes() {
        node.admit_cpu_compositing(scratch, sequential.as_deref_mut()).map_err(|error| format!(
            "Sequence {} frame {} cannot enter the current export compositor after explicit Effect route selection: {error}",
            node.sequence_id(), node.frame()
        ))?;
    }
    if scratch.has_sequential_render()
        || (sequential.is_some()
            && closure.nodes().iter().any(|node| {
                mondrian_renderer::timeline_plan_requires_continuity(node.evaluation().plan())
            }))
    {
        admit_ordered_export_media(&closure, &timeline.media, scratch)?;
    }
    Ok(ExportPicture::Frame(closure))
}

/// Account for original-grid sources before decoding or advancing any instance
/// in this output frame. Root and nested composites each retain their own
/// deduplicated media set. Only one node's decoder/working sources are live
/// at a time; already materialized child outputs are in the closure's bound.
fn admit_ordered_export_media(
    closure: &PreparedExportVisualClosure,
    dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    scratch: &TimelineCompositeScratch,
) -> Result<(), String> {
    let mut source_peak = 0_u64;
    for node in closure.nodes() {
        let mut sources = std::collections::HashSet::new();
        let mut retained = 0_u64;
        let mut largest = 0_u64;
        let mut observe = |media: &TimelineMediaPlan, decode_limit| -> Result<(), String> {
            let (key, request) = prepare_export_media_decode(
                dependencies,
                media,
                decode_limit,
                node.color_context(),
                None,
                ExportDecodedSourceRoute::CpuWorking,
            )?;
            if sources.insert(key) {
                let (width, height) = mondrian_media::preview::fit_target_size(
                    request.source_resolution.width,
                    request.source_resolution.height,
                    Some(request.decode_resolution.width),
                    Some(request.decode_resolution.height),
                );
                let bytes = u64::from(width)
                    .checked_mul(u64::from(height))
                    .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>() as u64))
                    .ok_or("ordered Export source byte estimate overflowed")?;
                retained = retained
                    .checked_add(bytes)
                    .ok_or("ordered Export source byte estimate overflowed")?;
                largest = largest.max(bytes);
            }
            Ok(())
        };
        let batches: std::collections::HashSet<_> = node
            .evaluation()
            .temporal_batches()
            .iter()
            .map(|batch| batch.placement())
            .collect();
        for (index, element) in node.evaluation().plan().elements.iter().enumerate() {
            match element {
                TimelineRenderPlanElement::Media(media) if !batches.contains(&media.placement) => {
                    observe(media, export_cpu_media_limit(node, index, None))?;
                }
                TimelineRenderPlanElement::CrossDissolve(transition) => {
                    for input in [&transition.left, &transition.right] {
                        if let TimelineTransitionInputPlan::Media(media) = input
                            && !batches.contains(&media.placement)
                        {
                            observe(media, None)?;
                        }
                    }
                }
                _ => {}
            }
        }
        // Match the existing producer allowance for decoded RGBA, alpha
        // normalization and two float color buffers. One buffer is already
        // charged as retained. This also covers the compositor's source-sized
        // Effect output and normalization scratch.
        let peak = largest
            .checked_mul(3)
            .and_then(|extra| retained.checked_add(extra))
            .and_then(|media| media.checked_add(node.evaluation().payload().planes.retained_bytes))
            .ok_or("ordered Export source working set overflowed")?;
        source_peak = source_peak.max(peak);
    }
    let catalogs = data_planes::catalog_bytes(closure)?;
    let active = closure
        .conservative_cpu_materialization_active_bytes()
        .map_err(|error| error.to_string())?
        .checked_add(catalogs)
        .and_then(|total| total.checked_add(source_peak))
        .ok_or("ordered Export active working set overflowed")?;
    scratch
        .admit_cpu_active_working_set(active, TimelineCpuCompositePrecision::Float32)
        .map_err(|error| {
            format!("ordered Export original media exceeds its CPU working-set grant: {error}")
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelineVisualExecutionIntent {
    Export,
    #[cfg(feature = "validation")]
    ReferenceOutput,
}

impl TimelineVisualExecutionIntent {
    fn evaluation_request(self, position: FramePosition) -> TimelineEvaluationRequest {
        match self {
            Self::Export => TimelineEvaluationRequest::export(position),
            #[cfg(feature = "validation")]
            Self::ReferenceOutput => TimelineEvaluationRequest::reference_output(position),
        }
    }
}

fn render_sequence_frame_into(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    sequence: &mondrian_timeline::sequence::Sequence,
    timeline_frame: i64,
    resolution: Resolution,
    color_context: ProgramColorContext,
    target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    render_sequence_sample_into(
        timeline,
        context,
        sequence,
        FramePosition::new(timeline_frame, sequence.time_base()),
        resolution,
        color_context,
        target,
    )
}

fn render_sequence_sample_into(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    sequence: &mondrian_timeline::sequence::Sequence,
    timeline_position: FramePosition,
    resolution: Resolution,
    color_context: ProgramColorContext,
    mut target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    // The delivery format alone defines byte geometry, for frames and fields.
    if let SequenceRenderTarget::Deliverable(canvas) = &mut target {
        context
            .delivery_pixels
            .frame
            .prepare_canvas(canvas, resolution.width, resolution.height)
            .map_err(|error| error.to_string())?;
    }
    let closure = prepare_export_visual_frame_closure(
        timeline,
        context.visual_session,
        context.cancellation,
        sequence,
        timeline_position,
        resolution,
        color_context,
        TimelineVisualExecutionIntent::Export,
        None,
        None,
    )?;
    execute_export_visual_frame_closure(timeline, context, &closure, target)
}

fn execute_export_visual_frame_closure(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    closure: &PreparedExportVisualClosure,
    target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    // Bind once, before choosing a backend. A GPU refusal can retry on the
    // CPU without replaying or changing the exact historical state.
    let Some((bound, held)) = auxiliary::bind_simulations(timeline, closure, context)? else {
        return execute_bound_visual_frame(timeline, context, closure, target);
    };
    auxiliary::with_cpu_reservation(context, held, |context| {
        execute_bound_visual_frame(timeline, context, &bound, target)
            .map_err(ExportPreparedVisualError::Execution)
    })
    .map_err(|e| e.to_string())
}

fn execute_bound_visual_frame(
    timeline: &TimelineExportSnapshot,
    context: &mut ExportFrameRenderContext<'_>,
    closure: &PreparedExportVisualClosure,
    mut target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    let materialization_bytes = data_planes::active_bytes(closure)?;
    context
        .visual_session
        .composite_scratch
        .admit_cpu_active_working_set(
            materialization_bytes,
            TimelineCpuCompositePrecision::Float32,
        )
        .map_err(|error| {
            format!("export visual closure exceeds its CPU working-set grant: {error}")
        })?;
    let resident_required = matches!(&target, SequenceRenderTarget::Resident(_));
    let deliverable_or_resident = matches!(
        &target,
        SequenceRenderTarget::Deliverable(_) | SequenceRenderTarget::Resident(_)
    );
    let gpu_supported = deliverable_or_resident
        && prepared_export_visual_closure_supports_gpu(
            closure,
            context.media,
            &mut context.visual_session.composite_scratch,
        );
    let cpu_float_supported = prepared_export_visual_closure_supports_cpu_float(closure);
    if resident_required && !gpu_supported {
        return Err(
            "resident export requires a fully GPU-native prepared visual closure".to_owned(),
        );
    }
    let use_gpu = gpu_supported
        && (resident_required
            || context.visual_session.resource_policy.opportunistic_gpu_acceleration
            || !cpu_float_supported)
        && context.visual_session.gpu_output.begin_visual_frame().is_ok();
    if resident_required && !use_gpu {
        return Err("resident export GPU visual runtime is unavailable".to_owned());
    }
    let mut mode = if use_gpu {
        ExportPreparedVisualMode::Gpu
    } else {
        ExportPreparedVisualMode::Cpu
    };
    loop {
        let mut adapter = ExportPreparedVisualAdapter {
            context,
            timeline,
            root_target: Some(target.reborrow()),
            mode,
        };
        let result = adapter.execute(closure);
        if mode == ExportPreparedVisualMode::Gpu && result.is_err() {
            // Drop every provisional picture on cancellation and terminal
            // failures too, including a partially assembled displacement.
            context.visual_session.gpu_output.discard_visual_frame();
        }
        match result {
            Ok(PreparedExportVisualOutput::Root) => return Ok(()),
            Ok(
                PreparedExportVisualOutput::NestedCpu(_)
                | PreparedExportVisualOutput::NestedGpu(_)
                | PreparedExportVisualOutput::EffectInputGpu(..),
            ) => {
                return Err(
                    "prepared export execution returned a nested frame for the root".to_owned(),
                );
            }
            Err(PreparedVisualExecutionError::Structure(error)) => {
                return Err(format!(
                    "prepared export visual execution failed closed: {error}"
                ));
            }
            Err(PreparedVisualExecutionError::Adapter(
                error @ (ExportPreparedVisualError::SpatialChainRefused { .. }
                | ExportPreparedVisualError::TemporalPictureRefused(_)),
            )) if mode == ExportPreparedVisualMode::Gpu
                && !resident_required
                && cpu_float_supported =>
            {
                if context.cancellation.is_canceled() {
                    return Err("export visual execution canceled".to_owned());
                }
                tracing::debug!(%error, "Retrying Export visual frame on CPU");
                match error {
                    ExportPreparedVisualError::SpatialChainRefused { .. } => {
                        let retries = &mut context
                            .visual_session
                            .visual_diagnostics
                            .gpu_visual_spatial_cpu_retries;
                        *retries = retries.saturating_add(1);
                    }
                    ExportPreparedVisualError::TemporalPictureRefused(_) => {
                        record_temporal_cpu_fallback(context)
                    }
                    ExportPreparedVisualError::Execution(_) => {
                        unreachable!("only a device refusal retries the visual closure")
                    }
                }
                mode = ExportPreparedVisualMode::Cpu;
            }
            Err(PreparedVisualExecutionError::Adapter(error)) => return Err(error.to_string()),
        }
    }
}

fn prepared_export_visual_closure_supports_cpu_float(
    closure: &PreparedExportVisualClosure,
) -> bool {
    closure.nodes().iter().all(|node| {
        node.evaluation()
            .plan()
            .elements
            .iter()
            .all(prepared_export_element_supports_cpu_float)
    })
}

fn prepared_export_element_supports_cpu_float(element: &TimelineRenderPlanElement) -> bool {
    match element {
        TimelineRenderPlanElement::RegisteredTransition(_) => true,
        TimelineRenderPlanElement::Media(media) => {
            compiled_effect_graph_supports_cpu_float(&media.effect_graph)
        }
        TimelineRenderPlanElement::BasicTitle(title) => {
            compiled_effect_graph_supports_cpu_float(&title.effect_graph)
        }
        TimelineRenderPlanElement::NestedSequence(nested) => {
            compiled_effect_graph_supports_cpu_float(&nested.effect_graph)
        }
        TimelineRenderPlanElement::SolidColor(solid) => {
            compiled_effect_graph_supports_cpu_float(&solid.effect_graph)
        }
        TimelineRenderPlanElement::Adjustment(adjustment) => {
            compiled_effect_graph_supports_cpu_float(&adjustment.effect_graph)
        }
        TimelineRenderPlanElement::TimelineGrade(grade) => {
            compiled_effect_graph_supports_cpu_float(&grade.effect_graph)
        }
        TimelineRenderPlanElement::CrossDissolve(transition) => {
            prepared_export_transition_input_supports_cpu_float(&transition.left)
                && prepared_export_transition_input_supports_cpu_float(&transition.right)
        }
    }
}

fn prepared_export_transition_input_supports_cpu_float(
    input: &TimelineTransitionInputPlan,
) -> bool {
    match input {
        TimelineTransitionInputPlan::Transparent => true,
        TimelineTransitionInputPlan::Media(media) => {
            compiled_effect_graph_supports_cpu_float(&media.effect_graph)
        }
        TimelineTransitionInputPlan::BasicTitle(title) => {
            compiled_effect_graph_supports_cpu_float(&title.effect_graph)
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            compiled_effect_graph_supports_cpu_float(&nested.effect_graph)
        }
        TimelineTransitionInputPlan::SolidColor(solid) => {
            compiled_effect_graph_supports_cpu_float(&solid.effect_graph)
        }
    }
}

fn compiled_effect_graph_supports_cpu_float(graph: &mondrian_effects::CompiledEffectGraph) -> bool {
    graph
        .admit_single_frame_backend_with_resolved_auxiliary(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32,
        )
        .is_ok()
}

fn prepared_export_visual_closure_supports_gpu(
    closure: &PreparedExportVisualClosure,
    media: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    closure.nodes().iter().all(|node| {
        let evaluation = node.evaluation();
        if !evaluation.payload().heterogeneous.is_empty() {
            return false;
        }
        // A history leaf returns the temporal schedule's output directly. Its
        // prefix is already in that schedule, not a second single-frame pass.
        if let Some((layer, _)) = resident_historical_temporal_input(node) {
            return !export_media_may_carry_associated_alpha(layer, media);
        }
        resident_media_temporal_batches(node)
            && evaluation
                .plan()
                .elements
                .iter()
                .all(|element| prepared_export_element_supports_gpu(element, media, scratch))
    })
}

fn resident_historical_temporal_input(
    node: &PreparedVisualFrameNode<PreparedExportNode>,
) -> Option<(
    &mondrian_renderer::TimelineMediaPlan,
    &TimelineTemporalDemandBatch,
)> {
    node.clip_effect_input()?;
    let [TimelineRenderPlanElement::Media(media)] = node.evaluation().plan().elements.as_slice()
    else {
        return None;
    };
    let [batch] = node.evaluation().temporal_batches() else {
        return None;
    };
    (media.placement == batch.placement() && resident_media_temporal_batch(batch))
        .then_some((media, batch))
}

fn resident_media_temporal_batches(node: &PreparedVisualFrameNode<PreparedExportNode>) -> bool {
    node.evaluation().temporal_batches().iter().all(|batch| {
        node.evaluation().plan().elements.iter().any(|element| {
            matches!(element,
            TimelineRenderPlanElement::Media(media) if media.placement == batch.placement())
        }) && resident_media_temporal_batch(batch)
    })
}

fn resident_media_temporal_batch(batch: &TimelineTemporalDemandBatch) -> bool {
    use mondrian_renderer::PreparedVisualAuxiliaryAddress;

    if batch.graph().requires_processor_input_service()
        || !batch
            .source_demands()
            .iter()
            .all(|demand| matches!(demand.source, TimelineTemporalSource::Media { .. }))
    {
        return false;
    }
    // These sources already materialize to exact CPU Float32 leaves. Child
    // visuals need a resident-leaf binding rather than a readback here.
    batch
        .visit_auxiliary_demands(
            |key, graph, _| match key.address {
                PreparedVisualAuxiliaryAddress::Authored(
                    mondrian_core::VisualSourceReference::Clip { .. }
                    | mondrian_core::VisualSourceReference::Sequence { .. },
                ) if graph.auxiliary_inputs().iter().any(|slot| {
                    graph
                        .time_displacement_binding(slot.slot())
                        .is_some_and(|(_, _, map)| map == key.slot)
                }) =>
                {
                    Ok(())
                }
                PreparedVisualAuxiliaryAddress::TimeDisplacement => Ok(()),
                PreparedVisualAuxiliaryAddress::Authored(
                    mondrian_core::VisualSourceReference::Asset { .. },
                )
                | PreparedVisualAuxiliaryAddress::GrainSample(_)
                | PreparedVisualAuxiliaryAddress::DataPlane(_)
                | PreparedVisualAuxiliaryAddress::InputHistory(_)
                | PreparedVisualAuxiliaryAddress::CleanPlate => Ok(()),
                _ => Err(()),
            },
            |_| (),
        )
        .is_ok()
        && batch.execution().plan_gpu_execution().is_ok()
}

fn prepared_export_element_supports_gpu(
    element: &TimelineRenderPlanElement,
    media: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    match element {
        TimelineRenderPlanElement::RegisteredTransition(_) => false,
        TimelineRenderPlanElement::Media(layer) => {
            prepared_export_media_supports_gpu(layer, media, scratch)
        }
        TimelineRenderPlanElement::BasicTitle(title) => {
            prepared_export_source_supports_gpu(&title.effect_graph, scratch)
        }
        TimelineRenderPlanElement::NestedSequence(nested) => {
            prepared_export_source_supports_gpu(&nested.effect_graph, scratch)
        }
        TimelineRenderPlanElement::SolidColor(solid) => {
            prepared_export_source_supports_gpu(&solid.effect_graph, scratch)
        }
        TimelineRenderPlanElement::Adjustment(adjustment) => {
            scratch.get_or_lower_effect_gpu_plan(&adjustment.effect_graph).is_ok()
        }
        TimelineRenderPlanElement::TimelineGrade(grade) => {
            scratch.get_or_lower_effect_gpu_plan(&grade.effect_graph).is_ok()
        }
        TimelineRenderPlanElement::CrossDissolve(transition) => {
            prepared_export_transition_input_supports_gpu(&transition.left, media, scratch)
                && prepared_export_transition_input_supports_gpu(&transition.right, media, scratch)
        }
    }
}

fn prepared_export_media_supports_gpu(
    layer: &mondrian_renderer::TimelineMediaPlan,
    media: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    !export_media_may_carry_associated_alpha(layer, media)
        && prepared_export_source_supports_gpu(&layer.effect_graph, scratch)
}

fn export_media_may_carry_associated_alpha(
    layer: &mondrian_renderer::TimelineMediaPlan,
    media: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
) -> bool {
    // The Float RGB decoder may retain an associated channel. A probe proves
    // its storage layout, while actual association is a decoded-frame fact.
    // Until the compositor consumes associated RGB, select the same prepared
    // CPU graph up front for these inputs and decode only once.
    matches!(
        layer.alpha_interpretation,
        AlphaInterpretation::Auto | AlphaInterpretation::Premultiplied
    ) && media.get(&layer.asset_id).is_some_and(|dependency| {
        dependency.interpretation.payload
            != mondrian_core::timeline_data::AssetColorPayload::NonColorData
            && dependency
                .source_video_stream
                .as_ref()
                .and_then(|stream| stream.proven_sampling())
                .is_some_and(|sampling| {
                    sampling.has_alpha && sampling.pixel_format.is_planar_float_rgb()
                })
    })
}

fn prepared_export_source_supports_gpu(
    graph: &Arc<mondrian_effects::CompiledEffectGraph>,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    use mondrian_effects::EffectColorDomain;

    match scratch.get_or_lower_effect_gpu_route(graph) {
        Ok(GpuRoute::Point(_)) => graph.auxiliary_inputs().is_empty(),
        Ok(GpuRoute::Spatial(pipeline)) => {
            pipeline.processing_domain() == EffectColorDomain::SceneLinearRgb
                && graph.auxiliary_inputs().iter().all(|input| {
                    pipeline.stages().iter().any(|stage| {
                        matches!(stage, mondrian_effects::EffectGpuStage::Spatial { pass, .. }
                            if pass.external_slots().any(|slot| slot == input.slot()))
                    })
                })
        }
        Err(_) => false,
    }
}

fn prepared_export_transition_input_supports_gpu(
    input: &TimelineTransitionInputPlan,
    media: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    match input {
        TimelineTransitionInputPlan::Transparent => true,
        TimelineTransitionInputPlan::Media(layer) => {
            prepared_export_media_supports_gpu(layer, media, scratch)
        }
        TimelineTransitionInputPlan::BasicTitle(title) => {
            prepared_export_source_supports_gpu(&title.effect_graph, scratch)
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            prepared_export_source_supports_gpu(&nested.effect_graph, scratch)
        }
        TimelineTransitionInputPlan::SolidColor(solid) => {
            prepared_export_source_supports_gpu(&solid.effect_graph, scratch)
        }
    }
}

fn record_temporal_cpu_fallback(context: &mut ExportFrameRenderContext<'_>) {
    let diagnostics = &mut context.visual_session.visual_diagnostics;
    diagnostics.temporal_gpu_cpu_fallbacks =
        diagnostics.temporal_gpu_cpu_fallbacks.saturating_add(1);
}

fn resolve_export_input_video_range(
    media_dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    asset_id: AssetId,
    interpretation: mondrian_core::timeline_data::AssetMediaInterpretation,
) -> DecodedVideoRangeContract {
    if let Some(stream) = media_dependencies
        .get(&asset_id)
        .and_then(|dependency| dependency.source_video_stream.as_ref())
        && stream.camera_raw.is_none()
    {
        return DecodedVideoRangeContract::from_video_stream(interpretation.range, stream);
    }
    if media_dependencies
        .get(&asset_id)
        .and_then(|dependency| dependency.source_video_stream.as_ref())
        .and_then(|stream| stream.camera_raw.as_ref())
        .is_some()
    {
        return DecodedVideoRangeContract::Automatic { probed_range: DecodedVideoRange::Full };
    }
    let detected = media_dependencies
        .get(&asset_id)
        .and_then(|dependency| dependency.color_diagnostic.as_ref())
        .map(|diagnostic| diagnostic.color_range)
        .unwrap_or(DecodedVideoRange::Unknown);
    DecodedVideoRangeContract::from_interpretation(interpretation.range, detected)
}

fn finish_empty_sequence_target(
    target: &mut SequenceRenderTarget<'_>,
    frame_contract: ExportFrameContract,
    width: u32,
    height: u32,
    working_color_space: WorkingColorSpace,
    sampling: mondrian_core::ImageSampling,
    alpha_mode: ExportAlphaMode,
) {
    match target {
        SequenceRenderTarget::Working(output) => {
            **output = Some(CpuColorFrame::working(WorkingRgbaF32Frame {
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                sampling,
                width,
                height,
                data: vec![[0.0, 0.0, 0.0, 0.0]; width as usize * height as usize],
                color_space: working_color_space,
            }));
        }
        SequenceRenderTarget::Deliverable(canvas) => match alpha_mode {
            ExportAlphaMode::FlattenBlack => {
                frame_contract.fill_black_opaque(canvas, width, height);
            }
            ExportAlphaMode::Preserve => canvas.fill(0),
        },
        SequenceRenderTarget::Resident(output) => {
            **output = None;
        }
    }
}

/// Immutable author and delivery facts for one export source-frame decode.
///
/// The request owns the renderer source-preparation intent so media decode
/// cannot reinterpret color-managed versus DataTexture execution while a job
/// is running. Source revision and physical stream authority remain frozen in
/// `dependency`.
struct ExportVideoLayerDecodeRequest<'a> {
    asset_id: AssetId,
    dependency: &'a crate::preset::ExportMediaDependency,
    source_sample: mondrian_core::SourceSampleTarget,
    decode_resolution: Resolution,
    source_resolution: Resolution,
    picture_geometry: ResolvedPictureGeometry,
    source_color: PreviewSourceColorContract,
    alpha_interpretation: AlphaInterpretation,
    preparation_intent: SourceFramePreparationIntent,
}

impl ExportVideoLayerDecodeRequest<'_> {
    fn supports_compact_yuv(&self) -> bool {
        !self.alpha_interpretation.requires_alpha_override()
            && !self.source_color.is_scene_linear()
            && !self.source_color.is_data_texture()
            && self.picture_geometry.scan() == mondrian_core::PictureScan::Progressive
            && self.dependency.source_video_stream.as_ref().is_some_and(|stream| {
                stream.camera_raw.is_none()
                    && mondrian_media::PreviewCompactCpuYuvHint::from_pixel_format(
                        stream.pixel_format,
                    )
                    .is_some()
            })
    }
}

/// Job-owned mutable execution services for one export source-frame decode.
///
/// Keeping these borrows outside `ExportVideoLayerDecodeRequest` makes the
/// immutable cache-authorizing request reusable without obscuring mutation of
/// the decoder and CPU color sessions.
struct ExportVideoLayerDecodeExecutionContext<'a> {
    color_session: &'a mut mondrian_renderer::RenderCpuColorExecutionSession,
    decode_context: &'a mut PreviewDecodeSessionContext,
    cancellation: &'a ExecutionCancellationToken,
    route: ExportDecodedSourceRoute,
    native_import_support: Option<&'a mondrian_renderer::GpuNativeDecodedFrameImportSupport>,
    temporal_working_sources: Option<&'a mut ExportTemporalWorkingSources>,
}

/// Job-owned retention shared by entering and off-time processor sources.
/// Every hit requires a fresh exact selection by Media for the given request.
struct ExportTemporalWorkingSources {
    max_bytes: usize,
    retained: VecDeque<(ExportTemporalWorkingSourceKey, CpuColorFrame)>,
}

impl ExportTemporalWorkingSources {
    // Limit lookup work and metadata even when the byte grant fits many tiny
    // images. Four entries can cover a current picture and three nearby taps.
    const MAX_FRAMES: usize = 4;

    fn get(&mut self, key: &ExportTemporalWorkingSourceKey) -> Option<CpuColorFrame> {
        let index = self.retained.iter().position(|(stored, _)| stored == key)?;
        let frame = self.retained.get(index)?.1.clone();
        self.promote(index);
        Some(frame)
    }

    fn promote(&mut self, index: usize) {
        if let Some(entry) = self.retained.remove(index) {
            self.retained.push_back(entry);
        }
    }

    fn touch_current(&mut self, current: &CpuColorFrame) {
        // Shared storage only establishes recency. Reuse still requires the
        // complete key from a new, exact Media selection.
        if let Some(index) =
            self.retained.iter().position(|(_, frame)| frame.shares_storage_with(current))
        {
            self.promote(index);
        }
    }

    fn insert(&mut self, key: ExportTemporalWorkingSourceKey, frame: &CpuColorFrame) {
        let capacity_bytes = |frame: &CpuColorFrame| {
            frame.rgba_f32().data.capacity() * std::mem::size_of::<[f32; 4]>()
        };
        let bytes = capacity_bytes(frame);
        if bytes > self.max_bytes {
            return;
        }
        let mut previous_bytes: usize =
            self.retained.iter().map(|(_, frame)| capacity_bytes(frame)).sum();
        while previous_bytes > self.max_bytes - bytes || self.retained.len() == Self::MAX_FRAMES {
            let (_, oldest) = self.retained.pop_front().expect("retained working-source frame");
            previous_bytes -= capacity_bytes(&oldest);
        }
        self.retained.push_back((key, frame.clone()));
    }
}

#[derive(PartialEq, Eq)]
struct ExportTemporalWorkingSourceKey {
    source_fingerprint: MediaFileFingerprint,
    video_stream_index: u32,
    pixels: mondrian_renderer::DecodedCpuSourceReuseToken,
    alpha: AlphaInterpretation,
    intent: SourceFramePreparationIntent,
    sampling: mondrian_core::ImageSampling,
    picture_geometry: ResolvedPictureGeometry,
}

fn decode_video_layer_scaled(
    request: ExportVideoLayerDecodeRequest<'_>,
    execution: ExportVideoLayerDecodeExecutionContext<'_>,
) -> Result<Arc<DecodedVideoLayer>, String> {
    let supports_compact_yuv =
        execution.route == ExportDecodedSourceRoute::GpuInput && request.supports_compact_yuv();
    let ExportVideoLayerDecodeRequest {
        asset_id,
        dependency,
        source_sample,
        decode_resolution,
        source_resolution,
        picture_geometry,
        source_color,
        alpha_interpretation,
        preparation_intent,
    } = request;
    let ExportVideoLayerDecodeExecutionContext {
        color_session,
        decode_context,
        cancellation,
        route,
        native_import_support,
        mut temporal_working_sources,
    } = execution;
    let path = dependency.path.as_path();
    if !dependency.source_fingerprint.authorizes_reuse() {
        return Err(format!(
            "asset={} path={} err=export decode request has incomplete source revision evidence",
            asset_id,
            path.display()
        ));
    }
    let video_stream_index = dependency.video_stream_index.ok_or_else(|| {
        format!(
            "asset={} path={} err=export decode request has no frozen physical video stream",
            asset_id,
            path.display()
        )
    })?;
    let mut media_request = PreviewDecodeRequest::new(
        path,
        source_sample,
        // Export owns a decoder session across frames; exact playback selection
        // retains forward decode while still seeking for discontinuous source time.
        PreviewDecodeAccessMode::PlaybackCursor,
        source_color,
    )
    .with_field_processing(
        mondrian_media::PreviewSourceFieldProcessing::from_picture_scan(picture_geometry.scan()),
    )
    .with_max_size(
        Some(decode_resolution.width),
        Some(decode_resolution.height),
    )
    .with_video_stream_index(video_stream_index)
    .with_fingerprint(dependency.source_fingerprint);
    if let Some(raw) = dependency
        .source_video_stream
        .as_ref()
        .and_then(|stream| stream.camera_raw.as_ref())
    {
        let intent = mondrian_media::CameraRawDecodeIntent::new(
            raw.adapter,
            dependency.interpretation.camera_raw,
        )
        .map_err(|error| {
            format!(
                "asset={} path={} invalid camera RAW export contract: {error}",
                asset_id,
                path.display()
            )
        })?;
        media_request = media_request.with_camera_raw(intent);
    }
    if supports_compact_yuv {
        media_request.representation = mondrian_media::PreviewDecodeRepresentation::CompactCpuYuv;
    }
    if route == ExportDecodedSourceRoute::GpuInput
        && !alpha_interpretation.requires_alpha_override()
        && !source_color.is_scene_linear()
        && !source_color.is_data_texture()
        && picture_geometry.scan() == mondrian_core::PictureScan::Progressive
        && let Some(support) = native_import_support
            .filter(|support| support.renderer_backend_ready && !support.routes.is_empty())
        && dependency.source_video_stream.as_ref().is_some_and(|stream| {
            stream.camera_raw.is_none()
                && mondrian_media::PreviewDecodeSource::from_probed_stream(
                    path.to_path_buf(),
                    dependency.source_fingerprint,
                    stream,
                )
                .is_ok_and(|source| source.native_surface_hint().is_some())
        })
    {
        // GPU input may be a native surface or a CPU image uploaded by the
        // existing compositor. Renderer import support is not a guarantee that
        // this codec/device can decode natively. Preserve that preference while
        // Media reports the actual payload/residency; explicit required-native
        // Media requests retain their fail-closed contract.
        media_request.representation = mondrian_media::PreviewDecodeRepresentation::NativeSurface;
        media_request.hardware_decode_request =
            mondrian_media::PreviewHardwareDecodeRequest::PreferGpuResident;
        media_request.hardware_decode_device_selector = support.hardware_decode_device_selector;
    }
    let decode_cancellation = cancellation.clone();
    let outcome =
        decode_context.decode_cancellable(media_request, move || decode_cancellation.is_canceled());
    let (decoded, decode_diagnostics, sampling) = match outcome {
        Ok(PreviewDecodeOutcome::Frame(frame)) => {
            let diagnostics = frame.diagnostics;
            let sampling = picture_geometry
                .image_sampling(Resolution { width: frame.width, height: frame.height })
                .map_err(|error| {
                    format!("asset={asset_id} invalid decoded image sampling: {error}")
                })?;
            (
                mondrian_renderer::DecodedCpuSourceFrame::from(frame),
                diagnostics,
                sampling,
            )
        }
        Ok(PreviewDecodeOutcome::FloatFrame(frame)) => {
            let diagnostics = frame.diagnostics;
            let sampling = picture_geometry
                .image_sampling(Resolution { width: frame.width, height: frame.height })
                .map_err(|error| {
                    format!("asset={asset_id} invalid decoded image sampling: {error}")
                })?;
            (
                mondrian_renderer::DecodedCpuSourceFrame::from(frame),
                diagnostics,
                sampling,
            )
        }
        Ok(PreviewDecodeOutcome::Unorm16Frame(frame)) => {
            let diagnostics = frame.diagnostics;
            let sampling = picture_geometry
                .image_sampling(Resolution { width: frame.width, height: frame.height })
                .map_err(|error| {
                    format!("asset={asset_id} invalid decoded image sampling: {error}")
                })?;
            (
                mondrian_renderer::DecodedCpuSourceFrame::from(frame),
                diagnostics,
                sampling,
            )
        }
        Ok(PreviewDecodeOutcome::CpuYuvFrame(frame)) => {
            if route != ExportDecodedSourceRoute::GpuInput
                || alpha_interpretation.requires_alpha_override()
            {
                return Err(
                    "compact source reached a CPU/alpha-normalizing Export route".to_owned(),
                );
            }
            let SourceFramePreparationIntent::ColorManaged(transform) = preparation_intent else {
                return Err("compact color source cannot enter DataTexture bypass".to_owned());
            };
            let diagnostics = frame.diagnostics;
            return Ok(Arc::new(DecodedVideoLayer {
                pixels: DecodedVideoLayerPixels::GpuYuv { frame: Arc::new(frame), transform },
                source_resolution,
                picture_geometry,
                source_fingerprint: dependency.source_fingerprint,
                video_stream_index,
                decode_diagnostics: Some(diagnostics),
                stage_diagnostics: RenderColorStageDiagnostics::default(),
            }));
        }
        Ok(PreviewDecodeOutcome::Canceled(_)) => {
            return Err(format!(
                "asset={} path={} err=export source-frame decode canceled unexpectedly",
                asset_id,
                path.display()
            ));
        }
        Ok(PreviewDecodeOutcome::NativeGpuFrame(frame)) => {
            if route != ExportDecodedSourceRoute::GpuInput
                || alpha_interpretation.requires_alpha_override()
            {
                return Err("native source reached a CPU/alpha-normalizing Export route".to_owned());
            }
            let SourceFramePreparationIntent::ColorManaged(transform) = preparation_intent else {
                return Err("native color source cannot enter DataTexture bypass".to_owned());
            };
            let source_color_space = source_color.color_space().ok_or_else(|| {
                "native Export source is missing its typed color identity".to_owned()
            })?;
            let diagnostics = frame.diagnostics;
            return Ok(Arc::new(DecodedVideoLayer {
                pixels: DecodedVideoLayerPixels::GpuNative {
                    frame: Arc::new(frame),
                    source_color_space,
                    transform,
                },
                source_resolution,
                picture_geometry,
                source_fingerprint: dependency.source_fingerprint,
                video_stream_index,
                decode_diagnostics: Some(diagnostics),
                stage_diagnostics: RenderColorStageDiagnostics::default(),
            }));
        }
        Err(err) => {
            return Err(format!(
                "asset={} path={} err={}",
                asset_id,
                path.display(),
                err
            ));
        }
    };
    let retain_key = temporal_working_sources.as_ref().and_then(|retention| {
        let bytes = decoded.working_rgba_bytes()?;
        (route == ExportDecodedSourceRoute::CpuWorking
            && bytes != 0
            && bytes <= retention.max_bytes
            && !decode_diagnostics.temporal_approximation
            && !preparation_intent.is_data_texture())
        .then(|| ExportTemporalWorkingSourceKey {
            source_fingerprint: dependency.source_fingerprint,
            video_stream_index,
            pixels: decoded.reuse_token(),
            alpha: alpha_interpretation,
            intent: preparation_intent.clone(),
            sampling,
            picture_geometry,
        })
    });
    if let Some(retention) = temporal_working_sources.as_deref_mut()
        && let Some(key) = retain_key.as_ref()
        && let Some(frame) = retention.get(key)
    {
        return Ok(Arc::new(DecodedVideoLayer {
            pixels: DecodedVideoLayerPixels::CpuWorking { frame, is_data_texture: false },
            source_resolution,
            picture_geometry,
            source_fingerprint: dependency.source_fingerprint,
            video_stream_index,
            decode_diagnostics: Some(decode_diagnostics),
            stage_diagnostics: RenderColorStageDiagnostics::default(),
        }));
    }
    let source: PreparedSourceFrame = prepare_decoded_cpu_source_frame(
        decoded,
        alpha_interpretation,
        preparation_intent,
        sampling,
    )
    .map_err(|err| {
        format!(
            "asset={} path={} source frame preparation failed: {}",
            asset_id,
            path.display(),
            err
        )
    })?;
    let (pixels, stage_diagnostics) = match route {
        ExportDecodedSourceRoute::CpuWorking => {
            let is_data_texture = source.is_data_texture();
            let execution = source
                .execute_cpu_with_session(color_session)
                .map_err(|err| format!("asset={asset_id} color transform failed: {err}"))?;
            (
                DecodedVideoLayerPixels::CpuWorking { frame: execution.frame, is_data_texture },
                execution.stage_diagnostics,
            )
        }
        ExportDecodedSourceRoute::GpuInput => (
            DecodedVideoLayerPixels::GpuInput(source),
            RenderColorStageDiagnostics::default(),
        ),
    };
    if let (Some(retention), Some(key), DecodedVideoLayerPixels::CpuWorking { frame, .. }) =
        (temporal_working_sources, retain_key, &pixels)
    {
        retention.insert(key, frame);
    }
    Ok(Arc::new(DecodedVideoLayer {
        pixels,
        source_resolution,
        picture_geometry,
        source_fingerprint: dependency.source_fingerprint,
        video_stream_index,
        decode_diagnostics: Some(decode_diagnostics),
        stage_diagnostics,
    }))
}

#[cfg(test)]
fn compute_timeline_render_range(
    timeline: &TimelineExportSnapshot,
) -> Result<TimelineRenderRange, String> {
    compute_timeline_render_range_with_cadence(
        timeline,
        timeline.sequence.settings.frame_rate,
        crate::preset::ExportFrameSampling::FrameHold,
    )
}

fn compute_timeline_render_range_for_delivery(
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
) -> Result<TimelineRenderRange, String> {
    compute_timeline_render_range_with_cadence(
        timeline,
        delivery.frame_rate,
        delivery.frame_sampling,
    )
}

fn compute_timeline_render_range_with_cadence(
    timeline: &TimelineExportSnapshot,
    output_frame_rate: Rational,
    frame_sampling: crate::preset::ExportFrameSampling,
) -> Result<TimelineRenderRange, String> {
    compute_sequence_render_range_with_cadence(
        &timeline.sequence,
        timeline.range,
        output_frame_rate,
        frame_sampling,
    )
}

fn compute_sequence_render_range_with_cadence(
    sequence: &mondrian_timeline::Sequence,
    selection: crate::preset::TimelineExportRange,
    output_frame_rate: Rational,
    frame_sampling: crate::preset::ExportFrameSampling,
) -> Result<TimelineRenderRange, String> {
    let resolved = selection.resolve(sequence).map_err(|error| error.to_string())?;
    let selected_time = resolved.time_range().map_err(|error| error.to_string())?;
    let output_frame_count = selected_time
        .duration
        .to_frame_position(output_frame_rate, FrameRounding::Ceil)
        .map_err(|error| error.to_string())?
        .frame;
    let total_frames = u64::try_from(output_frame_count.max(1))
        .map_err(|_| "export frame count exceeds unsigned capacity".to_owned())?;
    Ok(TimelineRenderRange {
        source_start: selected_time.start,
        total_frames,
        fps_num: output_frame_rate.num,
        fps_den: output_frame_rate.den,
        sequence_frame_rate: sequence.settings.frame_rate,
        frame_sampling,
    })
}

mod helpers;
pub use helpers::expected_export_video_signal;
pub(crate) use helpers::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod audio_source_owner_tests {
    use super::*;

    #[test]
    fn unused_owner_emits_no_lifecycle_and_needs_no_receipt() {
        let mut events = Vec::new();
        let closure = {
            let mut report = |event| events.push(event);
            ExportAudioSourceOwner::new(
                AudioSourceCacheConfig::new(16, 64 * 1024 * 1024, 2),
                &mut report,
            )
            .shutdown_until(Instant::now() + Duration::from_secs(1))
        };

        assert!(closure.is_none());
        assert!(events.is_empty());
    }

    #[test]
    fn job_owner_closes_nested_audio_cache_with_exact_lifecycle_events() {
        let mut events = Vec::new();
        let closure = {
            let mut report = |event| events.push(event);
            let mut owner = ExportAudioSourceOwner::new(
                AudioSourceCacheConfig::new(16, 64 * 1024 * 1024, 2),
                &mut report,
            );
            let cache = owner.cache(48_000).expect("create job audio cache");
            drop(cache);
            owner
                .shutdown_until(Instant::now() + Duration::from_secs(1))
                .expect("used owner closure")
        };

        assert_eq!(closure.cache.schema_version, 6);
        assert!(closure.all_resources_released(), "{closure:?}");
        assert_eq!(
            events,
            vec![
                ExportExecutionOwnerEvent::AudioSourceStarted,
                ExportExecutionOwnerEvent::AudioSourceClosed { all_resources_released: true },
            ]
        );
    }

    #[test]
    fn retained_cache_reference_is_reported_dirty_and_cannot_be_hidden_by_outcome() {
        let mut events = Vec::new();
        let retained_cache;
        let closure = {
            let mut report = |event| events.push(event);
            let mut owner = ExportAudioSourceOwner::new(
                AudioSourceCacheConfig::new(16, 64 * 1024 * 1024, 2),
                &mut report,
            );
            retained_cache = owner.cache(48_000).expect("create retained job audio cache");
            owner
                .shutdown_until(Instant::now() + Duration::from_secs(1))
                .expect("used owner closure")
        };

        assert_eq!(closure.external_cache_references, 1);
        assert!(!closure.all_resources_released());
        assert_eq!(
            events,
            vec![
                ExportExecutionOwnerEvent::AudioSourceStarted,
                ExportExecutionOwnerEvent::AudioSourceClosed { all_resources_released: false },
            ]
        );
        assert!(matches!(
            finish_export_with_audio_closure(
                JobExecutionResult::ReversibleWorkCompleted,
                Some(closure),
            ),
            JobExecutionResult::Failed(_)
        ));
        drop(retained_cache);
    }
}

#[cfg(test)]
#[path = "../queue_perf_tests.rs"]
mod perf_tests;
