//! 后台渲染队列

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
    EffectFrameExtent, EffectFrameTileF32, EffectProcessingBackend, EffectTemporalSourceIdentity,
    EffectWorkingPrecision, PreparedTemporalFrameSet,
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
    color::{
        GpuColorBackendContext, GpuColorExecutionSession, GpuProgramInput, GpuProgramOutputError,
        ProgramOutputBoundary, ProgramOutputModule, ProgramOutputRole, RenderColorStageDiagnostics,
        RenderColorStageGpuBlockerBreakdown, SourceColorModule, WorkingColorModule,
    },
    color_report_vocab, execute_prepared_visual_closure, prepare_decoded_cpu_source_frame,
    prepare_visual_frame_closure, project_affine_to_sampled_extents, project_basic_title_transform,
    BasicTitleRasterizer, ColorFrameResidency, CpuColorFrame, GpuColorFrameHandle,
    GpuColorFrameReadbackPlan, GpuColorFrameTextureFormat, GpuColorFrameWgpuResourcePool,
    GpuColorFrameWgpuResourcePoolOptions, GpuContext, GpuResidentEncoderInputLease,
    GpuVisualFrameElement, GpuVisualFrameExecutionResourceGrant, GpuVisualFrameExecutor,
    GpuVisualFrameRecord, GpuVisualFrameRequest, GpuVisualFrameSource, GpuVisualSourceLayer,
    GpuVisualTransitionInput, GpuWorkingFloatDecision, HeterogeneousCpuPrefixSource,
    HeterogeneousGpuCompletedEvidence, HeterogeneousGpuCompletedFrame,
    HeterogeneousGpuContinuationError, HeterogeneousGpuContinuationRequest,
    HeterogeneousGpuContinuationRuntime, PreparedSourceFrame, PreparedVisualChildCanvasPolicy,
    PreparedVisualExecutionAdapter, PreparedVisualExecutionError,
    PreparedVisualExecutionNodeInputs, PreparedVisualFrameClosure,
    PreparedVisualFrameClosureRequest, PreparedVisualFrameEvaluation, PreparedVisualFrameNode,
    PreparedVisualFrameNodeId, PreparedVisualMaterializationContract, PreparedVisualNestedSample,
    PreparedVisualProgram, RenderColorTransformGpuOptions, RenderGpuOutputExecutionResourceGrant,
    SourceFramePreparationIntent, TimelineAdjustmentLayer, TimelineBasicTitlePlan,
    TimelineCompositeColorPathSummary, TimelineCompositeDiagnostics,
    TimelineCompositeDomainBlockerBreakdown, TimelineCompositeElement,
    TimelineCompositeLegacyBreakdown, TimelineCompositeOptions, TimelineCompositeScratch,
    TimelineCpuCompositePrecision, TimelineCrossDissolveLayer, TimelineEffectColorRuntime,
    TimelineEvaluationRequest, TimelineFrameExecutionRequest, TimelineMediaLayer,
    TimelineMediaPlan, TimelineRenderPlanElement, TimelineSolidColorLayer,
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
    runtime: GpuColorExecutionSession,
    visual: Option<GpuVisualFrameExecutor>,
    heterogeneous_runtime: HeterogeneousGpuContinuationRuntime,
    native_import: Option<mondrian_renderer::NativeVideoImportRuntime>,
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

/// Diagnostics accumulated for one export job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ExportJobDiagnostics {
    /// Color-management diagnostics observed while rendering this job.
    pub color: ExportJobColorDiagnostics,
    /// Visual execution diagnostics observed by the immutable export attempt.
    pub visual: ExportJobVisualDiagnostics,
    /// Standards loudness/true-peak observation of the rendered Program audio.
    pub audio: Option<AudioLoudnessReport>,
    /// Independently verified encoded-essence reuse, when Smart Render won.
    pub smart_render: Option<ExportSmartRenderEvidence>,
    /// Byte-identical original Dynamic HDR file preservation evidence.
    pub dynamic_hdr_preservation: Option<ExportDynamicHdrPreservationEvidence>,
    /// Broadcaster-profile Program Output observation, when requested.
    pub broadcast_qc: Option<mondrian_broadcast::BroadcastQcReport>,
    /// Independent rescan of every final encoded picture, when requested.
    #[serde(default)]
    pub broadcast_artifact_qc: Option<crate::FinishedBroadcastArtifactReceipt>,
    /// Raw rejected final scan, including independent decoder cleanup.
    #[serde(default)]
    pub broadcast_artifact_qc_failure: Option<crate::FinishedBroadcastArtifactFailure>,
    /// Actual external regulatory analysis with native process closure.
    #[serde(default)]
    pub regulatory_pse: Option<crate::RegulatoryPseExecutionEvidence>,
    /// Final artifact QC after any independently bound regulatory obligation.
    #[serde(default)]
    pub broadcast_final_qc: Option<mondrian_broadcast::BroadcastQcReport>,
}

/// Dynamic metadata family proved on one byte-identical preserved source file.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExportDynamicHdrKind {
    /// Public SMPTE ST 2094-40 Application #4 syntax; not a brand-certification claim.
    St2094_40Application4,
    /// Dolby Vision metadata; licensing/qualification remains separately required.
    DolbyVision,
}

/// Bounded evidence that an original Dynamic HDR source file was preserved exactly.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportDynamicHdrPreservationEvidence {
    /// Sole source Asset whose complete file was copied.
    pub source_asset_id: AssetId,
    /// Dynamic metadata family proved before and after the copy.
    pub kind: ExportDynamicHdrKind,
    /// Exact source artifact byte length.
    pub source_bytes: u64,
    /// SHA-256 of the frozen source artifact.
    pub source_sha256: [u8; 32],
    /// SHA-256 of the staged output artifact.
    pub output_sha256: [u8; 32],
    /// Whether source and output digests matched exactly.
    pub byte_identity_verified: bool,
    /// Whether the copied output was independently probed for the requested family.
    pub output_metadata_reprobed: bool,
}

/// Bounded proof that Smart Render reused the exact admitted source video.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportSmartRenderEvidence {
    /// Sole source Asset whose encoded video packets were reused.
    pub source_asset_id: AssetId,
    /// Ordered packet count matched before and after remux.
    pub packet_count: u64,
    /// Encoded payload bytes matched before and after remux.
    pub payload_bytes: u64,
    /// Whether the independently captured packet digests were identical.
    pub packet_identity_verified: bool,
}

impl ExportJobDiagnostics {
    /// Build the versioned export color report for this job when color evidence exists.
    pub fn color_report(self, profile: impl Into<String>) -> Option<ExportColorHealthReport> {
        self.color.health_report(profile)
    }
}

/// Bounded diagnostic summary for the most recent completed heterogeneous
/// Effect frame. The renderer completion remains the exact token-list
/// authority.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportHeterogeneousCompletionEvidence {
    /// Complete compiled Effect graph fingerprint.
    pub graph_fingerprint: [u8; 32],
    /// Queue-owned immutable attempt generation.
    pub generation: u64,
    /// Exact Effect input/output width.
    pub width: u32,
    /// Exact Effect input/output height.
    pub height: u32,
    /// Deterministic frame seed bound to the GPU suffix.
    pub frame_seed: i64,
    /// Exact linear working-space identity proved across CPU and GPU execution.
    pub working_color_space: WorkingColorSpace,
    /// Number of frontier materializations proved complete by the renderer.
    pub completed_upload_count: u32,
    /// Last upload completion token in deterministic transfer order.
    pub last_completed_upload_token: u32,
    /// Final graph-output completion token proved by the renderer.
    pub completed_output_token: u32,
    /// Raw CPU-to-GPU upload bytes. Native frontier imports do not upload a CPU raster.
    pub upload_bytes: u64,
    /// Padded GPU-to-CPU readback bytes that completed.
    pub readback_bytes: u64,
}

impl ExportHeterogeneousCompletionEvidence {
    fn from_renderer(
        evidence: &HeterogeneousGpuCompletedEvidence,
        working_color_space: WorkingColorSpace,
    ) -> Option<Self> {
        let recorded = evidence.recorded();
        let completed_uploads = evidence.completed_uploads();
        Some(Self {
            graph_fingerprint: recorded.graph_fingerprint(),
            generation: recorded.generation(),
            width: recorded.frame_extent().width(),
            height: recorded.frame_extent().height(),
            frame_seed: recorded.frame_seed(),
            working_color_space,
            completed_upload_count: u32::try_from(completed_uploads.len()).ok()?,
            last_completed_upload_token: completed_uploads.last()?.pending_gpu_input_token().get(),
            completed_output_token: evidence.completed_output_token().get(),
            upload_bytes: recorded.upload_bytes(),
            readback_bytes: evidence.readback_bytes()?,
        })
    }
}

/// UI-independent visual execution evidence for one Export attempt.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExportJobVisualDiagnostics {
    /// Prepared visual nodes completed as GPU-resident working frames.
    pub gpu_visual_nodes_completed: u64,
    /// Compact YUV source branches completed by the shared Renderer input shader.
    pub gpu_visual_compact_yuv_sources: u64,
    /// Native decoder surfaces actually imported into the working graph.
    pub gpu_visual_native_sources: u64,
    /// Imported surfaces whose decoder execution was actually observed as hardware.
    pub gpu_visual_native_hardware_sources: u64,
    /// Imported surfaces whose decoder execution was actually observed as software.
    pub gpu_visual_native_software_sources: u64,
    /// Imported native surfaces without decoder hardware-execution observation.
    pub gpu_visual_native_unobserved_sources: u64,
    /// Native sampling completed, release worker consumed, and decode outputs released.
    pub native_source_consuming_shutdown: bool,
    /// Non-root Sequence outputs handed to their parent without CPU readback.
    pub gpu_visual_nested_outputs: u64,
    /// Typed non-color DataTexture uploads consumed by the GPU numeric bypass.
    pub gpu_visual_data_texture_uploads: u64,
    /// Final GPU visual outputs read back exactly at the encoder-pipe boundary.
    pub gpu_visual_output_readbacks: u64,
    /// High-water logical active texture bytes admitted by the GPU Visual Module.
    pub gpu_visual_peak_active_bytes: u64,
    /// High-water active texture count admitted by the GPU Visual Module.
    pub gpu_visual_peak_active_textures: u64,
    /// Working-float selection shared by every completed GPU visual node.
    pub gpu_visual_working_float_decision: Option<GpuWorkingFloatDecision>,
    /// Distinct conservative heterogeneous route contracts frozen by preflight.
    pub heterogeneous_route_contracts: u64,
    /// Frames whose heterogeneous attempt crossed into CPU-prefix execution.
    pub heterogeneous_frames_started: u64,
    /// Frames whose upload, exact GPU suffix, wait, and readback all completed.
    pub heterogeneous_frames_completed: u64,
    /// Terminal post-start heterogeneous failures.
    pub heterogeneous_terminal_failures: u64,
    /// Effect preflight observations with an exact CPU implementation; not executed routes.
    pub cpu_compatible_effect_checks: u64,
    /// Largest compositor active charge among the preflighted progressive
    /// frames, when all selected graphs permit independent CPU owners.
    /// Deferred Source requests and the owners' combined grants are separate.
    #[serde(default)]
    pub independent_cpu_materialization_peak_bytes: Option<u64>,
    /// Number of independent native CPU output ranges actually dispatched.
    #[serde(default)]
    pub independent_cpu_ranges: u32,
    /// Aggregate completed CPU-to-GPU bytes.
    pub heterogeneous_upload_bytes: u64,
    /// Aggregate completed GPU-to-CPU readback bytes.
    pub heterogeneous_readback_bytes: u64,
    /// Most recent bounded completion summary. Exact upload tokens remain in
    /// the renderer-owned completion for the live attempt.
    pub last_heterogeneous_completion: Option<ExportHeterogeneousCompletionEvidence>,
    /// Same-device resident HEVC admission attempts.
    pub resident_encode_admission_attempts: u64,
    /// Resident in-process HEVC Sessions that passed exact-device qualification.
    pub resident_encode_sessions: u64,
    /// Frames submitted without a host pixel boundary.
    pub resident_encode_frames: u64,
    /// Native GPU RGB-to-YCbCr conversions (Video Process or shared compute).
    pub resident_encode_video_process_submissions: u64,
    /// Encoded packets written to the video-only temporary artifact.
    pub resident_encode_packets: u64,
    /// Actual GPU transport allocation bytes, counted once on unified memory.
    pub resident_encode_transport_allocation_bytes: u64,
    /// The native codec worker has exited and been joined, rather than merely canceled.
    pub resident_encode_consuming_shutdown: bool,
    /// Host pixel readbacks on the resident route; must remain zero.
    pub resident_encode_cpu_pixel_readbacks: u64,
    /// Rawvideo pipe bytes on the resident route; must remain zero.
    pub resident_encode_rawvideo_pipe_bytes: u64,
    /// CPU-to-encoder pixel uploads on the resident route; must remain zero.
    pub resident_encode_cpu_pixel_uploads: u64,
    /// Final muxes that stream-copied resident video rather than decoding pixels.
    pub resident_encode_video_stream_copy_muxes: u64,
    /// Most recent pre-start resident route blocker, if rawvideo fallback won.
    pub resident_encode_blocker: Option<ExportResidentEncodeBlocker>,
    /// Exact generic video-encoder selection and renderer-to-encoder boundary.
    #[serde(default)]
    pub video_encoder: Option<crate::ExportVideoEncoderDiagnostics>,
}

/// Stable pre-start blocker for the narrow qualified resident HEVC route.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportResidentEncodeBlocker {
    /// Artifact or codec is outside HEVC Main/Main10 4:2:0.
    UnsupportedCodec,
    /// Alpha preservation cannot enter a subsampled hardware surface.
    AlphaPreservation,
    /// The CPU-only legalizer has no resident lowering.
    Legalizer,
    /// The authored signal cannot be represented exactly by the native conversion Adapter.
    Signal,
    /// Static HDR metadata has no exact in-process lowering.
    StaticHdrMetadata,
    /// VBV/constrained rate control is not implemented by this Adapter.
    RateControl,
    /// GOP semantics are outside the fixed closed-GOP route.
    CodingStructure,
    /// Frozen resident-surface grant cannot admit the codec pool.
    ResourceGrant,
    /// Requested QC needs a decoded delivery-picture observation before publication.
    BroadcastQcObservationRequired,
    /// The prepared visual schedule has an ordered CPU complete-image effect.
    SequentialCpuEffects,
    /// Platform, driver, exact-device conversion, or encoder Session was unavailable.
    BackendUnavailable,
}

/// Export color diagnostics observed on the real render path.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExportJobColorDiagnostics {
    /// Aggregated media color-diagnostic issues carried in the export input.
    pub asset_issue_summary: VideoColorDiagnosticIssueAggregate,
    /// Aggregated input color-resolution branches across rendered frames.
    pub input_resolution_source_counts: InputColorResolutionSourceCounts,
    /// Aggregated color-stage scheduling diagnostics across rendered frames.
    pub stage_diagnostics: RenderColorStageDiagnostics,
    /// Aggregated timeline composite color-path diagnostics across rendered frames.
    pub composite_diagnostics: TimelineCompositeDiagnostics,
    /// Number of timeline video frames that contributed color diagnostics.
    pub diagnosed_frames: u64,
    /// GPU export boundary attempts.
    pub gpu_output_attempts: u64,
    /// GPU export boundary attempts that fell back to CPU output transform.
    pub gpu_output_cpu_fallbacks: u64,
    /// Structured GPU export fallback reasons.
    pub gpu_output_fallback_reasons: ExportGpuOutputFallbackBreakdown,
    /// High-precision export output boundary failures observed while encoding.
    pub output_precision_failures: u64,
    /// Structured high-precision export output boundary failure reasons.
    pub output_precision_failure_reasons: ExportOutputPrecisionFailureBreakdown,
    /// Final export output transform semantic issues observed while encoding.
    pub output_transform_issues: u64,
    /// Structured final export output transform semantic issue reasons.
    pub output_transform_issue_reasons: ExportOutputTransformIssueBreakdown,
}

impl ExportJobColorDiagnostics {
    /// Record one export output boundary execution outcome.
    pub fn record_export_output_boundary(
        &mut self,
        attempts: u64,
        cpu_fallbacks: u64,
        fallback_reasons: ExportGpuOutputFallbackBreakdown,
    ) {
        self.gpu_output_attempts = self.gpu_output_attempts.saturating_add(attempts);
        self.gpu_output_cpu_fallbacks = self.gpu_output_cpu_fallbacks.saturating_add(cpu_fallbacks);
        self.gpu_output_fallback_reasons =
            self.gpu_output_fallback_reasons.accumulate(fallback_reasons);
    }

    /// Record one fail-closed high-precision export output boundary failure.
    pub fn record_output_precision_failure(&mut self, reason: ExportOutputPrecisionFailureReason) {
        self.output_precision_failures = self.output_precision_failures.saturating_add(1);
        self.output_precision_failure_reasons =
            self.output_precision_failure_reasons.add_reason(reason);
    }

    /// Record one semantic issue at the final export output transform.
    pub fn record_output_transform_issue(&mut self, reason: ExportOutputTransformIssueReason) {
        self.output_transform_issues = self.output_transform_issues.saturating_add(1);
        self.output_transform_issue_reasons =
            self.output_transform_issue_reasons.add_reason(reason);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExportGpuOutputFallbackReason {
    /// GPU context could not be created and color pipeline stayed on CPU.
    ContextUnavailable,
    /// GPU recording failed before command submission.
    RecordBoundaryFailed,
    /// Exact active texture/readback demand exceeded the frozen Export grant.
    ActiveWorkingSetRejected,
    /// GPU output path lacked an explicit readback buffer.
    MissingReadbackBuffer,
    /// GPU output readback map failed.
    ReadbackMapFailed,
    /// GPU output readback exceeded its monotonic bounded wait.
    ReadbackTimedOut,
    /// GPU output readback unpacking failed.
    ReadbackUnpackFailed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExportGpuOutputFallbackBreakdown {
    /// GPU context was unavailable or initialization failed.
    pub context_unavailable: u64,
    /// GPU recording failed before submission.
    pub record_boundary_failed: u64,
    /// Active texture/readback admission rejected the exact output plan.
    pub active_working_set_rejected: u64,
    /// GPU output planned readback buffer missing.
    pub missing_readback_buffer: u64,
    /// Readback map failed.
    pub readback_map_failed: u64,
    /// Readback exceeded its monotonic deadline.
    pub readback_timed_out: u64,
    /// Unpacking readback bytes failed.
    pub readback_unpack_failed: u64,
}

impl ExportGpuOutputFallbackBreakdown {
    /// Return total fallback count across all recorded reasons.
    pub fn total(&self) -> u64 {
        self.context_unavailable
            .saturating_add(self.record_boundary_failed)
            .saturating_add(self.active_working_set_rejected)
            .saturating_add(self.missing_readback_buffer)
            .saturating_add(self.readback_map_failed)
            .saturating_add(self.readback_timed_out)
            .saturating_add(self.readback_unpack_failed)
    }

    /// Merge another breakdown in place.
    pub fn accumulate(self, other: Self) -> Self {
        Self {
            context_unavailable: self.context_unavailable.saturating_add(other.context_unavailable),
            record_boundary_failed: self
                .record_boundary_failed
                .saturating_add(other.record_boundary_failed),
            active_working_set_rejected: self
                .active_working_set_rejected
                .saturating_add(other.active_working_set_rejected),
            missing_readback_buffer: self
                .missing_readback_buffer
                .saturating_add(other.missing_readback_buffer),
            readback_map_failed: self.readback_map_failed.saturating_add(other.readback_map_failed),
            readback_timed_out: self.readback_timed_out.saturating_add(other.readback_timed_out),
            readback_unpack_failed: self
                .readback_unpack_failed
                .saturating_add(other.readback_unpack_failed),
        }
    }

    /// Map one reason into a mut accumulator entry.
    pub fn add_reason(mut self, reason: ExportGpuOutputFallbackReason) -> Self {
        match reason {
            ExportGpuOutputFallbackReason::ContextUnavailable => {
                self.context_unavailable = self.context_unavailable.saturating_add(1)
            }
            ExportGpuOutputFallbackReason::RecordBoundaryFailed => {
                self.record_boundary_failed = self.record_boundary_failed.saturating_add(1)
            }
            ExportGpuOutputFallbackReason::ActiveWorkingSetRejected => {
                self.active_working_set_rejected =
                    self.active_working_set_rejected.saturating_add(1)
            }
            ExportGpuOutputFallbackReason::MissingReadbackBuffer => {
                self.missing_readback_buffer = self.missing_readback_buffer.saturating_add(1)
            }
            ExportGpuOutputFallbackReason::ReadbackMapFailed => {
                self.readback_map_failed = self.readback_map_failed.saturating_add(1)
            }
            ExportGpuOutputFallbackReason::ReadbackTimedOut => {
                self.readback_timed_out = self.readback_timed_out.saturating_add(1)
            }
            ExportGpuOutputFallbackReason::ReadbackUnpackFailed => {
                self.readback_unpack_failed = self.readback_unpack_failed.saturating_add(1)
            }
        }
        self
    }
}

/// Structured reason that a high-precision export output boundary failed closed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExportOutputPrecisionFailureReason {
    /// GPU output failed and the renderer-owned CPU float boundary was unavailable.
    FloatBoundaryUnavailable,
}

/// Structured high-precision export output boundary failure counts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExportOutputPrecisionFailureBreakdown {
    /// GPU output failed and the renderer-owned CPU float boundary was unavailable.
    pub float_boundary_unavailable: u64,
}

impl ExportOutputPrecisionFailureBreakdown {
    /// Return total failure count across all recorded reasons.
    pub fn total(&self) -> u64 {
        self.float_boundary_unavailable
    }

    /// Merge another breakdown in place.
    pub fn accumulate(self, other: Self) -> Self {
        Self {
            float_boundary_unavailable: self
                .float_boundary_unavailable
                .saturating_add(other.float_boundary_unavailable),
        }
    }

    /// Map one reason into a mut accumulator entry.
    pub fn add_reason(mut self, reason: ExportOutputPrecisionFailureReason) -> Self {
        match reason {
            ExportOutputPrecisionFailureReason::FloatBoundaryUnavailable => {
                self.float_boundary_unavailable = self.float_boundary_unavailable.saturating_add(1)
            }
        }
        self
    }
}

/// Structured reason for final export output transform semantic issues.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExportOutputTransformIssueReason {
    /// Tone mapping was requested but the export output boundary did not carry an OCIO view transform.
    ToneMapRequestedWithoutExportViewTransform,
}

/// Structured final export output transform semantic issue counts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExportOutputTransformIssueBreakdown {
    /// Tone mapping was requested without an export view/display-view transform.
    pub tone_map_requested_without_export_view_transform: u64,
}

impl ExportOutputTransformIssueBreakdown {
    /// Return total issue count across all recorded reasons.
    pub fn total(&self) -> u64 {
        self.tone_map_requested_without_export_view_transform
    }

    /// Merge another breakdown in place.
    pub fn accumulate(self, other: Self) -> Self {
        Self {
            tone_map_requested_without_export_view_transform: self
                .tone_map_requested_without_export_view_transform
                .saturating_add(other.tone_map_requested_without_export_view_transform),
        }
    }

    /// Map one reason into a mut accumulator entry.
    pub fn add_reason(mut self, reason: ExportOutputTransformIssueReason) -> Self {
        match reason {
            ExportOutputTransformIssueReason::ToneMapRequestedWithoutExportViewTransform => {
                self.tone_map_requested_without_export_view_transform =
                    self.tone_map_requested_without_export_view_transform.saturating_add(1)
            }
        }
        self
    }
}

/// Stable summary of export color-path diagnostics for UI, telemetry, and reports.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ExportJobColorDiagnosticsSummary {
    /// Aggregated media color-diagnostic issues carried in the export input.
    pub asset_issue_summary: VideoColorDiagnosticIssueAggregate,
    /// Timeline video frames that contributed color diagnostics.
    pub diagnosed_frames: u64,
    /// Inputs resolved from detected media metadata.
    pub detected_metadata: u64,
    /// Inputs resolved from user overrides.
    pub override_count: u64,
    /// Inputs resolved by missing-metadata policy assumptions.
    pub policy_assumptions: u64,
    /// Inputs bypassing color management as data/utility textures.
    pub data_textures: u64,
    /// Inputs rejected by missing-metadata policy.
    pub policy_rejections: u64,
    /// Inputs resolved from explicit metadata or user overrides.
    pub explicit_metadata_or_override: u64,
    /// CPU input color-transform stages.
    pub cpu_input_stages: u64,
    /// CPU output/display/export color-transform stages.
    pub cpu_output_stages: u64,
    /// Native GPU color-transform stages.
    pub gpu_color_stages: u64,
    /// GPU scheduling blockers across native GPU color stages.
    pub gpu_blockers: u64,
    /// Structured native GPU blocker reasons.
    pub gpu_blocker_breakdown: RenderColorStageGpuBlockerBreakdown,
    /// Upload/readback transfer stages around color work.
    pub transfer_stages: u64,
    /// Export output attempts through GPU final-output boundary recording.
    pub gpu_output_attempts: u64,
    /// GPU output attempts that fell back to CPU output transform.
    pub gpu_output_cpu_fallbacks: u64,
    /// Structured GPU output fallback reasons for export output boundary.
    pub gpu_output_fallback_reasons: ExportGpuOutputFallbackBreakdown,
    /// Fail-closed high-precision export output boundary failures.
    pub output_precision_failures: u64,
    /// Structured high-precision export output boundary failure reasons.
    pub output_precision_failure_reasons: ExportOutputPrecisionFailureBreakdown,
    /// Final export output transform semantic issues.
    pub output_transform_issues: u64,
    /// Structured final export output transform semantic issue reasons.
    pub output_transform_issue_reasons: ExportOutputTransformIssueBreakdown,
    /// Float/linear timeline composites.
    pub float_linear_composites: u64,
    /// Legacy RGBA8 timeline composites.
    pub legacy_rgba8_composites: u64,
    /// Structured legacy RGBA8 fallback reason count.
    pub legacy_reason_total: u64,
    /// Structured legacy RGBA8 fallback reasons.
    pub legacy_breakdown: TimelineCompositeLegacyBreakdown,
    /// Composite plans blocked on unresolved effect-domain semantics.
    pub blocked_color_domain_composites: u64,
    /// Structured unresolved effect-domain reasons.
    pub domain_blockers: TimelineCompositeDomainBlockerBreakdown,
    /// Whether all diagnosed composites stayed in the float/linear path.
    pub fully_float_linear: bool,
    /// Whether native GPU color scheduling was free of upload/readback and blockers.
    pub gpu_path_ready: bool,
}

/// Schema version for export color health reports.
pub const EXPORT_COLOR_HEALTH_REPORT_SCHEMA_VERSION: u32 = 6;

/// Versioned export color health report for UI, telemetry, perf, and job artifacts.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExportColorHealthReport {
    /// Report schema version.
    pub schema_version: u32,
    /// Applied report profile.
    pub profile: String,
    /// Overall export color health verdict.
    pub verdict: ExportColorHealthVerdict,
    /// Stable export color diagnostics summary used as report evidence.
    pub summary: ExportJobColorDiagnosticsSummary,
    /// Structured checks by export color-pipeline area.
    pub checks: Vec<ExportColorHealthCheck>,
    /// Prioritized machine-readable root causes.
    pub root_causes: Vec<ExportColorHealthRootCause>,
    /// Suggested engineering or operator actions.
    pub actions: Vec<ExportColorHealthAction>,
}

/// Overall export color health verdict.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum ExportColorHealthVerdict {
    /// Export color path met all fail-closed checks.
    Pass,
    /// Export color path passed hard checks but has warning evidence.
    Warn,
    /// Export color path violated a fail-closed check.
    Fail,
}

/// Export color diagnostic area.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum ExportColorHealthArea {
    /// Evidence capture and frame coverage.
    CaptureIntegrity,
    /// Input media metadata and policy handling.
    InputColorPolicy,
    /// Renderer color-stage scheduling.
    StageScheduling,
    /// Timeline compositing precision and legacy paths.
    CompositePath,
}

/// Export color health check severity.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum ExportColorHealthSeverity {
    /// Check passed.
    Pass,
    /// Check produced warning evidence.
    Warn,
    /// Check failed.
    Fail,
}

/// One export color health check.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExportColorHealthCheck {
    /// Diagnostic area for this check.
    pub area: ExportColorHealthArea,
    /// Stable check code.
    pub code: &'static str,
    /// Check severity.
    pub severity: ExportColorHealthSeverity,
    /// Observed value.
    pub observed: u64,
    /// Optional target or threshold.
    pub limit: Option<u64>,
}

/// One export color health root cause.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExportColorHealthRootCause {
    /// Diagnostic area for this root cause.
    pub area: ExportColorHealthArea,
    /// Stable root-cause code.
    pub code: &'static str,
    /// Root-cause severity.
    pub severity: ExportColorHealthSeverity,
    /// Compact evidence string.
    pub evidence: String,
}

/// One export color health action.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExportColorHealthAction {
    /// Diagnostic area for this action.
    pub area: ExportColorHealthArea,
    /// Stable action code.
    pub code: &'static str,
    /// Human-readable action.
    pub description: &'static str,
}

impl ExportJobColorDiagnosticsSummary {
    /// Build the versioned export color health report for this summary.
    pub fn health_report(self, profile: impl Into<String>) -> ExportColorHealthReport {
        let mut checks = Vec::new();
        let mut root_causes = Vec::new();
        let mut actions = Vec::new();

        push_export_min_check(
            &mut checks,
            ExportColorHealthArea::CaptureIntegrity,
            "diagnosed_frames_present",
            self.diagnosed_frames,
            1,
        );
        push_export_bool_check(
            &mut checks,
            ExportColorHealthArea::CompositePath,
            color_report_vocab::check::FULLY_FLOAT_LINEAR,
            self.fully_float_linear,
        );
        push_export_bool_check(
            &mut checks,
            ExportColorHealthArea::StageScheduling,
            color_report_vocab::check::GPU_PATH_READY,
            self.gpu_path_ready,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::StageScheduling,
            color_report_vocab::check::GPU_BLOCKERS,
            self.gpu_blockers,
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::StageScheduling,
            color_report_vocab::check::TRANSFER_STAGES,
            self.transfer_stages,
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::StageScheduling,
            "export_gpu_output_cpu_fallbacks",
            self.gpu_output_cpu_fallbacks,
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::CompositePath,
            "export_output_precision_failures",
            self.output_precision_failures,
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::CompositePath,
            "export_output_transform_issues",
            self.output_transform_issues,
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::CompositePath,
            color_report_vocab::check::LEGACY_REASON_TOTAL,
            self.legacy_reason_total,
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::CompositePath,
            color_report_vocab::check::EFFECT_DOMAIN_BLOCKERS,
            self.domain_blockers.total().max(self.blocked_color_domain_composites),
            0,
        );
        push_export_max_check(
            &mut checks,
            ExportColorHealthArea::InputColorPolicy,
            color_report_vocab::check::POLICY_REJECTIONS,
            self.policy_rejections,
            0,
        );
        let warning_count = self.asset_issue_summary.diagnostics_with_warnings;
        checks.push(ExportColorHealthCheck {
            area: ExportColorHealthArea::InputColorPolicy,
            code: "media_warnings",
            severity: if warning_count > 0 {
                ExportColorHealthSeverity::Warn
            } else {
                ExportColorHealthSeverity::Pass
            },
            observed: warning_count,
            limit: Some(0),
        });
        let dynamic_hdr_sources = self
            .asset_issue_summary
            .diagnostics_with_dynamic_hdr10_plus
            .saturating_add(self.asset_issue_summary.diagnostics_with_dolby_vision_config);
        checks.push(ExportColorHealthCheck {
            area: ExportColorHealthArea::InputColorPolicy,
            code: "dynamic_hdr_metadata_sources",
            severity: if dynamic_hdr_sources > 0 {
                ExportColorHealthSeverity::Warn
            } else {
                ExportColorHealthSeverity::Pass
            },
            observed: dynamic_hdr_sources,
            limit: Some(0),
        });

        push_export_root_causes_and_actions(self, &mut root_causes, &mut actions);

        let has_failures =
            checks.iter().any(|check| check.severity == ExportColorHealthSeverity::Fail);
        let has_warnings =
            checks.iter().any(|check| check.severity == ExportColorHealthSeverity::Warn);
        let verdict = if has_failures {
            ExportColorHealthVerdict::Fail
        } else if has_warnings {
            ExportColorHealthVerdict::Warn
        } else {
            ExportColorHealthVerdict::Pass
        };

        ExportColorHealthReport {
            schema_version: EXPORT_COLOR_HEALTH_REPORT_SCHEMA_VERSION,
            profile: profile.into(),
            verdict,
            summary: self,
            checks,
            root_causes,
            actions,
        }
    }
}

fn push_export_min_check(
    checks: &mut Vec<ExportColorHealthCheck>,
    area: ExportColorHealthArea,
    code: &'static str,
    observed: u64,
    limit: u64,
) {
    checks.push(ExportColorHealthCheck {
        area,
        code,
        severity: if observed < limit {
            ExportColorHealthSeverity::Fail
        } else {
            ExportColorHealthSeverity::Pass
        },
        observed,
        limit: Some(limit),
    });
}

fn push_export_max_check(
    checks: &mut Vec<ExportColorHealthCheck>,
    area: ExportColorHealthArea,
    code: &'static str,
    observed: u64,
    limit: u64,
) {
    checks.push(ExportColorHealthCheck {
        area,
        code,
        severity: if observed > limit {
            ExportColorHealthSeverity::Fail
        } else {
            ExportColorHealthSeverity::Pass
        },
        observed,
        limit: Some(limit),
    });
}

fn push_export_bool_check(
    checks: &mut Vec<ExportColorHealthCheck>,
    area: ExportColorHealthArea,
    code: &'static str,
    passed: bool,
) {
    checks.push(ExportColorHealthCheck {
        area,
        code,
        severity: if passed {
            ExportColorHealthSeverity::Pass
        } else {
            ExportColorHealthSeverity::Fail
        },
        observed: if passed { 1 } else { 0 },
        limit: Some(1),
    });
}

fn push_export_root_causes_and_actions(
    summary: ExportJobColorDiagnosticsSummary,
    root_causes: &mut Vec<ExportColorHealthRootCause>,
    actions: &mut Vec<ExportColorHealthAction>,
) {
    if summary.diagnosed_frames == 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::CaptureIntegrity,
            "missing_export_color_evidence",
            ExportColorHealthSeverity::Fail,
            "diagnosed_frames=0".to_owned(),
            "inspect_export_render_path",
            "Ensure export jobs record frame color diagnostics from the real render path.",
        );
    }
    if summary.asset_issue_summary.diagnostics_with_warnings > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::InputColorPolicy,
            "asset_color_diagnostics_warning",
            ExportColorHealthSeverity::Warn,
            format!(
                "diagnostics_with_warnings={}",
                summary.asset_issue_summary.diagnostics_with_warnings
            ),
            "inspect_asset_color_warning_evidence",
            "Inspect source media color diagnostic warnings before trusting export color policy.",
        );
    }
    if summary.asset_issue_summary.diagnostics_with_dynamic_hdr10_plus > 0
        || summary.asset_issue_summary.diagnostics_with_dolby_vision_config > 0
    {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::InputColorPolicy,
            "dynamic_hdr_metadata_not_preserved",
            ExportColorHealthSeverity::Warn,
            format!(
                "hdr10_plus_sources={} dolby_vision_sources={}",
                summary
                    .asset_issue_summary
                    .diagnostics_with_dynamic_hdr10_plus,
                summary
                    .asset_issue_summary
                    .diagnostics_with_dolby_vision_config
            ),
            "use_validated_dynamic_hdr_authoring",
            "Rendered export strips source HDR10+/Dolby Vision metadata; use a validated dynamic-HDR authoring workflow for dynamic delivery.",
        );
    }
    if summary.policy_rejections > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::InputColorPolicy,
            color_report_vocab::root_cause::INPUT_COLOR_POLICY_REJECTED_SOURCE,
            ExportColorHealthSeverity::Fail,
            format!("policy_rejections={}", summary.policy_rejections),
            color_report_vocab::action::INSPECT_ASSET_COLOR_DIAGNOSTICS,
            "Inspect per-asset color diagnostics and missing-metadata policy before export.",
        );
    }
    if summary.gpu_blockers > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::StageScheduling,
            "export_gpu_color_stage_blocked",
            ExportColorHealthSeverity::Fail,
            format!(
                "gpu_blockers={} shader={} ocio_resource={} wrapper={} pipeline={} \
                 ocio_config={} ocio_processor={} shader_extraction={}",
                summary.gpu_blockers,
                summary.gpu_blocker_breakdown.shader_module_not_prepared,
                summary.gpu_blocker_breakdown.ocio_resource_bind_group_not_prepared,
                summary.gpu_blocker_breakdown.fullscreen_wrapper_not_prepared,
                summary.gpu_blocker_breakdown.render_pipeline_not_prepared,
                summary.gpu_blocker_breakdown.ocio_config_not_loaded,
                summary.gpu_blocker_breakdown.ocio_processor_unavailable,
                summary.gpu_blocker_breakdown.ocio_gpu_shader_extraction_failed
            ),
            color_report_vocab::action::INSPECT_GPU_BLOCKERS,
            "Inspect renderer GPU color blocker breakdown before relying on export GPU scheduling.",
        );
    }
    if summary.transfer_stages > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::StageScheduling,
            "export_transfer_stage_present",
            ExportColorHealthSeverity::Fail,
            format!("transfer_stages={}", summary.transfer_stages),
            color_report_vocab::action::REMOVE_TRANSFER_STAGE,
            "Trace export source uploads and encoder-boundary readbacks before claiming GPU residency.",
        );
    }
    if summary.gpu_output_cpu_fallbacks > 0 || summary.gpu_output_fallback_reasons.total() > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::StageScheduling,
            "export_gpu_output_fallback",
            ExportColorHealthSeverity::Fail,
            format!(
                "gpu_output_attempts={} cpu_fallbacks={} context_unavailable={} record_failed={} active_working_set_rejected={} missing_readback_buffer={} readback_map_failed={} readback_timed_out={} readback_unpack_failed={}",
                summary.gpu_output_attempts,
                summary.gpu_output_cpu_fallbacks,
                summary.gpu_output_fallback_reasons.context_unavailable,
                summary.gpu_output_fallback_reasons.record_boundary_failed,
                summary.gpu_output_fallback_reasons.active_working_set_rejected,
                summary.gpu_output_fallback_reasons.missing_readback_buffer,
                summary.gpu_output_fallback_reasons.readback_map_failed,
                summary.gpu_output_fallback_reasons.readback_timed_out,
                summary.gpu_output_fallback_reasons.readback_unpack_failed
            ),
            "inspect_export_gpu_output_fallback",
            "Trace export GPU output attempts and keep CPU fallback reasons explicit.",
        );
    }
    if summary.output_precision_failures > 0 || summary.output_precision_failure_reasons.total() > 0
    {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::CompositePath,
            "export_output_precision_failure",
            ExportColorHealthSeverity::Fail,
            format!(
                "output_precision_failures={} float_boundary_unavailable={}",
                summary.output_precision_failures,
                summary
                    .output_precision_failure_reasons
                    .float_boundary_unavailable
            ),
            "inspect_export_float_output_boundary",
            "Inspect why both the GPU output path and renderer-owned CPU float output boundary failed.",
        );
    }
    if summary.output_transform_issues > 0 || summary.output_transform_issue_reasons.total() > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::CompositePath,
            "export_output_transform_issue",
            ExportColorHealthSeverity::Fail,
            format!(
                "output_transform_issues={} tone_map_requested_without_export_view_transform={}",
                summary.output_transform_issues,
                summary
                    .output_transform_issue_reasons
                    .tone_map_requested_without_export_view_transform,
            ),
            "inspect_export_output_intent",
            "Inspect why the engine-owned output intent did not resolve an OCIO View.",
        );
    }
    if summary.legacy_rgba8_composites > 0 || summary.legacy_reason_total > 0 {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::CompositePath,
            color_report_vocab::root_cause::LEGACY_RGBA8_COMPOSITE_PATH,
            ExportColorHealthSeverity::Fail,
            format!(
                "fully_float_linear={} legacy_reason_total={}",
                summary.fully_float_linear, summary.legacy_reason_total
            ),
            color_report_vocab::action::MIGRATE_LEGACY_COMPOSITE_REASON,
            "Use structured legacy RGBA8 reasons to migrate export composites back to float/linear.",
        );
    }
    if summary.blocked_color_domain_composites > 0 || !summary.domain_blockers.is_empty() {
        push_export_root_cause_with_action(
            root_causes,
            actions,
            ExportColorHealthArea::CompositePath,
            color_report_vocab::root_cause::EFFECT_DOMAIN_UNRESOLVED,
            ExportColorHealthSeverity::Fail,
            format!(
                "blocked_composites={} media={} solid={} adjustment={}",
                summary.blocked_color_domain_composites,
                summary.domain_blockers.media_effect,
                summary.domain_blockers.solid_effect,
                summary.domain_blockers.adjustment_effect
            ),
            color_report_vocab::action::RESOLVE_EFFECT_DOMAIN_TRANSITIONS,
            "Resolve every effect-domain edge through the renderer OCIO planner; never run it as scene-linear or RGBA8.",
        );
    }
}

fn push_export_root_cause_with_action(
    root_causes: &mut Vec<ExportColorHealthRootCause>,
    actions: &mut Vec<ExportColorHealthAction>,
    area: ExportColorHealthArea,
    root_code: &'static str,
    severity: ExportColorHealthSeverity,
    evidence: String,
    action_code: &'static str,
    action_description: &'static str,
) {
    if !root_causes.iter().any(|root| root.code == root_code) {
        root_causes.push(ExportColorHealthRootCause { area, code: root_code, severity, evidence });
    }
    if !actions.iter().any(|action| action.code == action_code) {
        actions.push(ExportColorHealthAction {
            area,
            code: action_code,
            description: action_description,
        });
    }
}

impl ExportJobColorDiagnostics {
    /// Record the aggregated media color-diagnostic issues for this export job.
    pub fn record_asset_issue_summary(&mut self, summary: VideoColorDiagnosticIssueAggregate) {
        self.asset_issue_summary = summary;
    }

    /// Record color-resolution counts observed while rendering one frame.
    pub fn record_input_resolution_counts(&mut self, counts: InputColorResolutionSourceCounts) {
        self.input_resolution_source_counts.accumulate(counts);
        self.diagnosed_frames = self.diagnosed_frames.saturating_add(1);
    }

    /// Record all color diagnostics observed while rendering one frame.
    pub fn record_frame_diagnostics(
        &mut self,
        input_counts: InputColorResolutionSourceCounts,
        stage_diagnostics: RenderColorStageDiagnostics,
        composite_diagnostics: TimelineCompositeDiagnostics,
    ) {
        self.input_resolution_source_counts.accumulate(input_counts);
        self.stage_diagnostics.accumulate(stage_diagnostics);
        self.composite_diagnostics.accumulate(composite_diagnostics);
        self.diagnosed_frames = self.diagnosed_frames.saturating_add(1);
    }

    /// Return the renderer-owned composite color-path summary for this export job.
    pub fn composite_color_path_summary(self) -> TimelineCompositeColorPathSummary {
        self.composite_diagnostics.color_path_summary()
    }

    /// Build the versioned export color report when this diagnostic set has color evidence.
    pub fn health_report(self, profile: impl Into<String>) -> Option<ExportColorHealthReport> {
        self.summary().map(|summary| summary.health_report(profile))
    }

    /// Return a stable export color diagnostics summary when this job has color evidence.
    pub fn summary(self) -> Option<ExportJobColorDiagnosticsSummary> {
        let counts = self.input_resolution_source_counts;
        let stages = self.stage_diagnostics;
        let composite = self.composite_color_path_summary();
        if self.asset_issue_summary.diagnostics == 0
            && self.diagnosed_frames == 0
            && counts.total() == 0
            && stages.total_stages == 0
            && composite.composite_plans() == 0
            && self.output_precision_failures == 0
            && self.output_precision_failure_reasons.total() == 0
            && self.output_transform_issues == 0
            && self.output_transform_issue_reasons.total() == 0
        {
            return None;
        }
        Some(ExportJobColorDiagnosticsSummary {
            asset_issue_summary: self.asset_issue_summary,
            diagnosed_frames: self.diagnosed_frames,
            detected_metadata: counts.detected_metadata,
            override_count: counts.override_count,
            policy_assumptions: counts.policy_assumptions(),
            data_textures: counts.data_textures(),
            policy_rejections: counts.policy_rejections(),
            explicit_metadata_or_override: counts.explicit_metadata_or_override(),
            cpu_input_stages: stages.cpu_input_stages,
            cpu_output_stages: stages.cpu_output_stages,
            gpu_color_stages: stages.gpu_color_stages,
            gpu_blockers: stages.gpu_blockers,
            gpu_blocker_breakdown: stages.gpu_blocker_breakdown,
            transfer_stages: stages.upload_stages.saturating_add(stages.readback_stages),
            gpu_output_attempts: self.gpu_output_attempts,
            gpu_output_cpu_fallbacks: self.gpu_output_cpu_fallbacks,
            gpu_output_fallback_reasons: self.gpu_output_fallback_reasons,
            output_precision_failures: self.output_precision_failures,
            output_precision_failure_reasons: self.output_precision_failure_reasons,
            output_transform_issues: self.output_transform_issues,
            output_transform_issue_reasons: self.output_transform_issue_reasons,
            float_linear_composites: composite.float_linear_composites,
            legacy_rgba8_composites: composite.legacy_rgba8_composites,
            legacy_reason_total: composite.legacy_breakdown.total(),
            legacy_breakdown: composite.legacy_breakdown,
            blocked_color_domain_composites: composite.blocked_composites,
            domain_blockers: composite.domain_blockers,
            fully_float_linear: composite.is_fully_float_linear(),
            gpu_path_ready: {
                if self.gpu_output_attempts == 0 && self.gpu_output_cpu_fallbacks == 0 {
                    self.output_precision_failures == 0
                        && self.output_precision_failure_reasons.total() == 0
                        && self.output_transform_issues == 0
                        && self.output_transform_issue_reasons.total() == 0
                } else {
                    self.gpu_output_cpu_fallbacks == 0
                        && self.gpu_output_fallback_reasons.total() == 0
                        && self.output_precision_failures == 0
                        && self.output_precision_failure_reasons.total() == 0
                        && self.output_transform_issues == 0
                        && self.output_transform_issue_reasons.total() == 0
                        && stages.gpu_blockers == 0
                }
            },
        })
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

fn execute_professional_delivery_export(
    job: &RenderJob,
    final_output: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> JobExecutionResult {
    if let Err(reason) = validate_frozen_ancillary(&job.config) {
        return JobExecutionResult::Failed(reason);
    }
    let Some(author_output) = job.config.preset.professional_delivery().cloned() else {
        return JobExecutionResult::Failed(
            "professional delivery executor received a non-professional preset".to_owned(),
        );
    };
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
    let contract = match resolve_professional_delivery(
        &author_output,
        delivery.resolution,
        delivery.frame_rate,
        delivery.bit_depth,
        delivery.video_range,
        delivery.chroma_sampling,
        delivery.color_target.color_space,
        job.config.timeline.sequence.settings.audio_channel_layout,
    ) {
        Ok(contract) => contract,
        Err(error) => return JobExecutionResult::Failed(error.to_string()),
    };
    if job.config.timeline.sequence.settings.field_order
        != mondrian_core::timeline_data::FieldOrder::Progressive
    {
        return JobExecutionResult::Failed(
            "qualified IMF/AS-11/DCP rows require progressive Program Output".to_owned(),
        );
    }
    if contract.layout == DeliverableLayout::ImmutableDirectory
        && job.config.output_policy != ExportOutputPolicy::CreateNew
    {
        return JobExecutionResult::Failed(
            "IMF and DCP packages support immutable CreateNew publication only".to_owned(),
        );
    }
    let range = match compute_timeline_render_range_for_delivery(&job.config.timeline, &delivery) {
        Ok(range) if range.total_frames > 0 => range,
        Ok(_) => {
            return JobExecutionResult::Failed("professional delivery range is empty".to_owned())
        }
        Err(error) => return JobExecutionResult::Failed(error),
    };
    let toolchain = match ProfessionalDeliveryToolchain::discover_with_bmx(
        author_output.profile,
        job.config.approved_bmx.clone(),
    ) {
        Ok(toolchain) => toolchain,
        Err(error) => return JobExecutionResult::Failed(error.to_string()),
    };
    if let Err(error) = toolchain.qualify_for_until(
        author_output.profile,
        Instant::now() + Duration::from_secs(30),
        cancel,
    ) {
        return JobExecutionResult::Failed(error.to_string());
    }
    let parent = final_output.parent().unwrap_or_else(|| Path::new("."));
    let work = match tempfile::Builder::new()
        .prefix("mondrian-professional-delivery-")
        .tempdir_in(parent)
    {
        Ok(work) => work,
        Err(error) => {
            return JobExecutionResult::Failed(format!(
                "failed to allocate professional delivery work directory: {error}"
            ));
        }
    };

    let Some(prepared_visual) =
        job.config.timeline.prepared_execution().map(|execution| execution.visual())
    else {
        return JobExecutionResult::Failed(
            "professional delivery has no admitted visual execution closure".to_owned(),
        );
    };
    let resource_policy = execution_gate.resource_policy();
    let mut visual_session = match ExportVisualRenderSession::for_execution_generation(
        execution_gate.attempt_generation(),
        resource_policy,
        prepared_visual,
    ) {
        Ok(session) => session,
        Err(error) => return JobExecutionResult::Failed(error),
    };
    let export_color_context = match resolved_export_color_context(&job.config.timeline, &delivery)
    {
        Ok(context) => context,
        Err(error) => return JobExecutionResult::Failed(error),
    };
    if let Err(outcome) = preflight_timeline_visual_range_at_resolution(
        &job.config.timeline,
        range,
        delivery.field_order,
        Resolution {
            width: delivery.resolution.width,
            height: delivery.resolution.height,
        },
        export_color_context,
        cancel,
        || execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel),
        &mut visual_session,
    ) {
        return outcome;
    }
    let media_diagnostics = match export_media_diagnostic_set(&job.config.timeline) {
        Ok(diagnostics) => diagnostics,
        Err(error) => return JobExecutionResult::Failed(error),
    };
    if let Err(error) = validate_timeline_dynamic_hdr_delivery(
        &job.config.timeline,
        media_diagnostics.issue_summary,
    ) {
        return JobExecutionResult::Failed(error);
    }
    let (wave_path, audio_analysis) = match render_professional_pcm24_wave(
        work.path(),
        &job.config.timeline,
        range,
        contract.audio_sample_rate,
        cancel,
        execution_gate,
        report,
        audio_owner,
    ) {
        Ok(value) => value,
        Err(outcome) => return outcome,
    };
    let mca_labels = work.path().join("stereo-mca-labels.txt");
    if let Err(error) = write_stereo_mca_labels(&mca_labels, &author_output.metadata.language) {
        return JobExecutionResult::Failed(error);
    }
    let initial_diagnostics = ExportRenderInitialDiagnostics {
        asset_issue_summary: media_diagnostics.issue_summary,
        audio_analysis: Some(audio_analysis),
    };
    let mut final_diagnostics = ExportJobDiagnostics::default();
    let video_output = {
        let mut capture_diagnostics = |diagnostics: ExportJobDiagnostics| {
            final_diagnostics = diagnostics.clone();
            report_diagnostics(diagnostics);
        };
        match render_professional_picture_essence(
            work.path(),
            author_output.profile,
            &job.config.timeline,
            range,
            &delivery,
            job.config.broadcast_qc.as_ref(),
            cancel,
            execution_gate,
            report,
            &mut capture_diagnostics,
            &mut visual_session,
            initial_diagnostics,
        ) {
            Ok(path) => path,
            Err(outcome) => return outcome,
        }
    };
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Encoding, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::encoding(0.94));
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Packaging, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::packaging(0.95));

    match author_output.profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => {
            let staging = match OwnedPublicationDirectory::create_sibling(
                final_output,
                &format!("export-{}", job.id()),
            ) {
                Ok(staging) => staging,
                Err(error) => {
                    return JobExecutionResult::Failed(format!(
                        "failed to reserve IMF package staging directory: {error:#}"
                    ));
                }
            };
            let picture_pattern = staging.path().join("picture_{fp_uuid}.mxf");
            let mut picture_command = toolchain.imf_picture_command(
                &video_output,
                &picture_pattern,
                &author_output.metadata.title,
            );
            if let Err(outcome) =
                run_professional_tool(&mut picture_command, "IMF picture wrapping", cancel)
            {
                return outcome;
            }
            let audio_pattern = staging.path().join("audio_{fp_uuid}.mxf");
            let mut audio_command =
                toolchain.imf_audio_command(&wave_path, &mca_labels, &audio_pattern);
            if let Err(outcome) =
                run_professional_tool(&mut audio_command, "IMF audio wrapping", cancel)
            {
                return outcome;
            }
            let (picture_path, picture_id) = match find_bmx_track(staging.path(), "picture_") {
                Ok(value) => value,
                Err(error) => return JobExecutionResult::Failed(error),
            };
            let (audio_path, audio_id) = match find_bmx_track(staging.path(), "audio_") {
                Ok(value) => value,
                Err(error) => return JobExecutionResult::Failed(error),
            };
            for path in [&picture_path, &audio_path] {
                let mut command = toolchain.bmx_reimport_command(path, false);
                if let Err(outcome) =
                    run_professional_tool(&mut command, "IMF MXF reimport", cancel)
                {
                    return outcome;
                }
            }
            let picture_descriptor_xml = match extract_imf_descriptor_xml(
                &toolchain,
                &picture_path,
                &work.path().join("photon-picture"),
                "IMF picture",
                cancel,
            ) {
                Ok(xml) => xml,
                Err(outcome) => return outcome,
            };
            let audio_descriptor_xml = match extract_imf_descriptor_xml(
                &toolchain,
                &audio_path,
                &work.path().join("photon-audio"),
                "IMF audio",
                cancel,
            ) {
                Ok(xml) => xml,
                Err(outcome) => return outcome,
            };
            let picture_relative = match PackageRelativePath::new(
                picture_path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
            ) {
                Ok(path) => path,
                Err(error) => return JobExecutionResult::Failed(error.to_string()),
            };
            let audio_relative = match PackageRelativePath::new(
                audio_path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
            ) {
                Ok(path) => path,
                Err(error) => return JobExecutionResult::Failed(error.to_string()),
            };
            let Some(audio_duration) = range.total_frames.checked_mul(1_920) else {
                return JobExecutionResult::Failed(
                    "IMF audio resource duration exceeds the supported integer range".to_owned(),
                );
            };
            let request = ProfessionalPackageBuildRequest {
                profile: author_output.profile,
                metadata: author_output.metadata.clone(),
                composition_id: crate::professional_delivery::CompositionPlaylistId::new(),
                packing_list_id: crate::professional_delivery::PackingListId::new(),
                issued_at: Timestamp::now(),
                document_ids: ProfessionalPackageDocumentIds::new(),
                picture: ProfessionalPackageTrack {
                    id: picture_id,
                    path: picture_relative,
                    role: PackageAssetRole::PictureTrack,
                    imf: Some(ImfTrackMetadata {
                        essence_descriptor_id: PackageElementId::new(),
                        essence_descriptor_xml: picture_descriptor_xml,
                        edit_rate: Rational::FPS_25,
                        intrinsic_duration: range.total_frames,
                        source_duration: range.total_frames,
                    }),
                },
                audio: Some(ProfessionalPackageTrack {
                    id: audio_id,
                    path: audio_relative,
                    role: PackageAssetRole::AudioTrack,
                    imf: Some(ImfTrackMetadata {
                        essence_descriptor_id: PackageElementId::new(),
                        essence_descriptor_xml: audio_descriptor_xml,
                        edit_rate: Rational::new(48_000, 1),
                        intrinsic_duration: audio_duration,
                        source_duration: audio_duration,
                    }),
                }),
                edit_rate: contract.edit_rate,
                duration: range.total_frames,
            };
            if let Err(error) = build_and_validate_package(staging.path(), &request) {
                return JobExecutionResult::Failed(format!(
                    "IMF package validation failed: {error}"
                ));
            }
            let mut photon = toolchain.photon_imp_validation_command(staging.path());
            let photon_output = match run_professional_tool_capture(
                &mut photon,
                "IMF Photon package validation",
                cancel,
            ) {
                Ok(output) => output,
                Err(outcome) => return outcome,
            };
            if photon_output.contains("FATAL") || photon_output.contains("ERROR") {
                return JobExecutionResult::Failed(
                    "IMF Photon package validation reported an error".to_owned(),
                );
            }
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Validating, cancel) {
                return JobExecutionResult::Cancelled;
            }
            report(ExportProgress::validating(0.975));
            publish_professional_directory(staging, final_output, cancel, execution_gate, report)
        }
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => {
            let ancillary_input = match &job.config.frozen_ancillary {
                Some(program) => match st436::prepare(program, work.path(), cancel) {
                    Ok(path) => Some(path),
                    Err(outcome) => return outcome,
                },
                None => None,
            };
            let staging = match OwnedPublicationFile::create_sibling(
                final_output,
                &format!("export-{}", job.id()),
            ) {
                Ok(staging) => staging,
                Err(error) => {
                    return JobExecutionResult::Failed(format!(
                        "failed to reserve AS-11 staging file: {error:#}"
                    ));
                }
            };
            let partial_output = staging.path().to_path_buf();
            let reservation = staging.release_for_external_writer();
            let mut command = toolchain.as11_x9_command(
                &video_output,
                &wave_path,
                &mca_labels,
                &partial_output,
                &author_output.metadata.title,
            );
            if let Some(input) = &ancillary_input {
                ProfessionalDeliveryToolchain::attach_as11_ancillary(&mut command, input);
            }
            if let Err(outcome) = run_professional_tool(&mut command, "AS-11 X9 wrapping", cancel) {
                return outcome;
            }
            let mut inspect = toolchain.bmx_reimport_command(&partial_output, true);
            let inspection =
                match run_professional_tool_capture(&mut inspect, "AS-11 X9 reimport", cancel) {
                    Ok(output) => output,
                    Err(outcome) => return outcome,
                };
            for required in [
                "op_label        : OP1A",
                "edit_rate       : 60000/1001",
                "essence_type    : AVC_High_422",
                "component_depth : 10",
                "channel_count        : 2",
                "bits_per_sample      : 24",
                "spec_identifier : urn:smpte:ul:060e2b34.04010101.0d010801.05090000",
                "is_complete     : true",
                "last_frame      : true",
            ] {
                if !inspection.contains(required) {
                    return JobExecutionResult::Failed(format!(
                        "AS-11 X9 reimport evidence is missing {required:?}"
                    ));
                }
            }
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Validating, cancel) {
                return JobExecutionResult::Cancelled;
            }
            report(ExportProgress::validating(0.98));
            if let Some(program) = &job.config.frozen_ancillary
                && let Err(outcome) = st436::verify(program, &partial_output, cancel)
            {
                return outcome;
            }
            if let Err(reason) = validate_snapshot_media_revisions(&job.config.timeline) {
                return JobExecutionResult::Failed(reason);
            }
            let staging = match reservation.reclaim() {
                Ok(staging) => staging,
                Err(error) => {
                    return JobExecutionResult::Failed(format!(
                        "AS-11 staging object identity changed: {error:#}"
                    ));
                }
            };
            if job.config.broadcast_qc.is_some() {
                let expectations = match final_broadcast_qc::as11_expectations(
                    &contract,
                    &job.config.timeline.sequence.settings,
                    &delivery,
                    range.total_frames,
                ) {
                    Ok(expectations) => expectations,
                    Err(detail) => return JobExecutionResult::Failed(detail),
                };
                if let Err(outcome) = final_broadcast_qc::verify(
                    job,
                    &staging,
                    &expectations,
                    range.total_frames,
                    cancel,
                    &mut final_diagnostics,
                    report_diagnostics,
                ) {
                    return outcome;
                }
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
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => {
            let staging = match OwnedPublicationDirectory::create_sibling(
                final_output,
                &format!("export-{}", job.id()),
            ) {
                Ok(staging) => staging,
                Err(error) => {
                    return JobExecutionResult::Failed(format!(
                        "failed to reserve DCP package staging directory: {error:#}"
                    ));
                }
            };
            let picture_id = PackageAssetId::new();
            let audio_id = PackageAssetId::new();
            let picture_path = staging.path().join("picture.mxf");
            let audio_path = staging.path().join("audio.mxf");
            let mut picture_command = toolchain.dcp_picture_command(
                &video_output,
                &picture_path,
                picture_id,
                range.total_frames,
            );
            if let Err(outcome) =
                run_professional_tool(&mut picture_command, "DCP picture wrapping", cancel)
            {
                return outcome;
            }
            let mut audio_command = toolchain.dcp_audio_command(
                &wave_path,
                &audio_path,
                audio_id,
                range.total_frames,
                &author_output.metadata.language,
            );
            if let Err(outcome) =
                run_professional_tool(&mut audio_command, "DCP audio wrapping", cancel)
            {
                return outcome;
            }
            for path in [&picture_path, &audio_path] {
                let mut inspect = toolchain.asdcp_reimport_command(path);
                if let Err(outcome) =
                    run_professional_tool(&mut inspect, "DCP AS-DCP reimport", cancel)
                {
                    return outcome;
                }
            }
            let picture_relative = match PackageRelativePath::new("picture.mxf") {
                Ok(path) => path,
                Err(error) => return JobExecutionResult::Failed(error.to_string()),
            };
            let audio_relative = match PackageRelativePath::new("audio.mxf") {
                Ok(path) => path,
                Err(error) => return JobExecutionResult::Failed(error.to_string()),
            };
            let request = ProfessionalPackageBuildRequest {
                profile: author_output.profile,
                metadata: author_output.metadata,
                composition_id: crate::professional_delivery::CompositionPlaylistId::new(),
                packing_list_id: crate::professional_delivery::PackingListId::new(),
                issued_at: Timestamp::now(),
                document_ids: ProfessionalPackageDocumentIds::new(),
                picture: ProfessionalPackageTrack {
                    id: picture_id,
                    path: picture_relative,
                    role: PackageAssetRole::PictureTrack,
                    imf: None,
                },
                audio: Some(ProfessionalPackageTrack {
                    id: audio_id,
                    path: audio_relative,
                    role: PackageAssetRole::AudioTrack,
                    imf: None,
                }),
                edit_rate: contract.edit_rate,
                duration: range.total_frames,
            };
            if let Err(error) = build_and_validate_package(staging.path(), &request) {
                return JobExecutionResult::Failed(format!(
                    "DCP package validation failed: {error}"
                ));
            }
            if !execution_gate.wait_at_boundary(ExportProgressPhase::Validating, cancel) {
                return JobExecutionResult::Cancelled;
            }
            report(ExportProgress::validating(0.975));
            let mut verify = toolchain.dcp_package_validation_command(staging.path());
            if let Err(outcome) = run_dcp_package_validator(
                &mut verify,
                cancel,
                Instant::now() + Duration::from_secs(6 * 60 * 60),
            ) {
                return outcome;
            }
            publish_professional_directory(staging, final_output, cancel, execution_gate, report)
        }
    }
}

fn render_professional_pcm24_wave(
    work: &Path,
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    sample_rate: u32,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    audio_owner: &mut ExportAudioSourceOwner<'_>,
) -> Result<(PathBuf, AudioLoudnessReport), JobExecutionResult> {
    let raw_path = work.join("primary-audio.f32le");
    let wave_path = work.join("primary-audio.wav");
    let prepared_audio = timeline
        .prepared_execution()
        .and_then(|execution| execution.audio())
        .ok_or_else(|| {
            JobExecutionResult::Failed(
                "professional delivery has no admitted primary Program Output audio closure"
                    .to_owned(),
            )
        })?;
    let (_, sample_frames) =
        timeline_audio_sample_range(range, sample_rate).map_err(JobExecutionResult::Failed)?;
    let analysis = if prepared_audio.execution_demand().requires_execution() {
        let mut analysis = None;
        match render_timeline_audio_to_pcm_f32(
            &raw_path,
            timeline,
            prepared_audio.primary_output(),
            range,
            sample_rate,
            AudioChannelLayout::Stereo,
            audio_owner,
            cancel,
            execution_gate,
            report,
            &mut analysis,
        ) {
            JobExecutionResult::ReversibleWorkCompleted => analysis.ok_or_else(|| {
                JobExecutionResult::Failed(
                    "professional delivery audio completed without analysis evidence".to_owned(),
                )
            })?,
            other => return Err(other),
        }
    } else {
        write_silent_pcm_f32(&raw_path, sample_frames, 2).map_err(JobExecutionResult::Failed)?;
        AudioLoudnessReport::digital_silence(u64::try_from(sample_frames).map_err(|_| {
            JobExecutionResult::Failed(
                "professional delivery audio duration exceeds evidence capacity".to_owned(),
            )
        })?)
    };
    let mut command = mondrian_media::ffmpeg_command()
        .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
    let resource_policy = execution_gate.resource_policy();
    apply_external_filter_thread_args(&mut command, resource_policy);
    apply_external_codec_thread_args(&mut command, resource_policy);
    command
        .arg("-hide_banner")
        .arg("-nostdin")
        .arg("-y")
        .arg("-f")
        .arg("f32le")
        .arg("-ar")
        .arg(sample_rate.to_string())
        .arg("-ac")
        .arg("2")
        .arg("-i")
        .arg(&raw_path);
    apply_external_codec_thread_args(&mut command, resource_policy);
    command
        .arg("-map")
        .arg("0:a:0")
        .arg("-c:a")
        .arg("pcm_s24le")
        .arg("-f")
        .arg("wav")
        .arg(&wave_path);
    run_professional_tool(&mut command, "professional PCM24 WAV encoding", cancel)?;
    Ok((wave_path, analysis))
}

fn write_silent_pcm_f32(path: &Path, frames: usize, channels: usize) -> Result<(), String> {
    let file = std::fs::File::create(path)
        .map_err(|error| format!("failed to create silent PCM staging file: {error}"))?;
    let mut writer = BufWriter::new(file);
    let chunk = vec![0_u8; 16 * 1024 * channels * std::mem::size_of::<f32>()];
    let mut bytes_remaining = frames
        .checked_mul(channels)
        .and_then(|samples| samples.checked_mul(std::mem::size_of::<f32>()))
        .ok_or_else(|| "silent PCM staging byte count overflow".to_owned())?;
    while bytes_remaining > 0 {
        let count = bytes_remaining.min(chunk.len());
        writer
            .write_all(&chunk[..count])
            .map_err(|error| format!("failed to write silent PCM staging file: {error}"))?;
        bytes_remaining -= count;
    }
    writer
        .flush()
        .map_err(|error| format!("failed to flush silent PCM staging file: {error}"))
}

#[allow(clippy::too_many_arguments)]
fn render_professional_picture_essence(
    work: &Path,
    profile: ProfessionalDeliveryProfile,
    timeline: &TimelineExportSnapshot,
    range: TimelineRenderRange,
    delivery: &ResolvedExportDeliveryContract,
    broadcast_qc_profile: Option<&mondrian_broadcast::BroadcastQcProfile>,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
    report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
    visual_session: &mut ExportVisualRenderSession,
    initial_diagnostics: ExportRenderInitialDiagnostics,
) -> Result<PathBuf, JobExecutionResult> {
    let (width, height) = (delivery.resolution.width, delivery.resolution.height);
    let input_pixel_format = match profile {
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => "xyz12le",
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25
        | ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => {
            export_frame_contract(delivery).ffmpeg_pix_fmt()
        }
    };
    let output = match profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => work.join("picture.prores"),
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => work.join("picture.h264"),
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => {
            let directory = work.join("j2c");
            std::fs::create_dir(&directory).map_err(|error| {
                JobExecutionResult::Failed(format!("failed to create DCP J2C staging: {error}"))
            })?;
            directory
        }
    };
    let mut command = mondrian_media::ffmpeg_command()
        .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
    let resource_policy = execution_gate.resource_policy();
    apply_external_filter_thread_args(&mut command, resource_policy);
    apply_external_codec_thread_args(&mut command, resource_policy);
    command
        .arg("-hide_banner")
        .arg("-nostdin")
        .arg("-y")
        .arg("-f")
        .arg("rawvideo")
        .arg("-pix_fmt")
        .arg(input_pixel_format)
        .arg("-s:v")
        .arg(format!("{width}x{height}"))
        .arg("-r")
        .arg(format!("{}/{}", range.fps_num, range.fps_den))
        .arg("-i")
        .arg("pipe:0")
        .arg("-an");
    apply_external_codec_thread_args(&mut command, resource_policy);
    match profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => {
            command
                .arg("-vf")
                .arg("format=yuv422p10le")
                .arg("-c:v")
                .arg("prores_ks")
                .arg("-profile:v")
                .arg("3")
                .arg("-vendor")
                .arg("apl0")
                .arg("-f")
                .arg("rawvideo")
                .arg(&output);
        }
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => {
            apply_export_video_signal_args(&mut command, &timeline.sequence.settings, delivery);
            command
                .arg("-pix_fmt")
                .arg("yuv422p10le")
                .arg("-c:v")
                .arg("libx264")
                .arg("-profile:v")
                .arg("high422")
                .arg("-level:v")
                .arg("4.1")
                .arg("-g")
                .arg("1")
                .arg("-keyint_min")
                .arg("1")
                .arg("-sc_threshold")
                .arg("0")
                .arg("-bf")
                .arg("0")
                .arg("-f")
                .arg("h264")
                .arg(&output);
        }
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => {
            command
                .arg("-c:v")
                .arg("libopenjpeg")
                .arg("-format")
                .arg("j2k")
                .arg("-profile:v")
                .arg("cinema2k")
                .arg("-cinema_mode")
                .arg("2k_24")
                .arg("-pix_fmt")
                .arg("xyz12le")
                .arg("-start_number")
                .arg("0")
                .arg("-frames:v")
                .arg(range.total_frames.to_string())
                .arg("-f")
                .arg("image2")
                .arg(output.join("frame_%06d.j2c"));
        }
    }
    let policy = SupervisedProcessPolicy {
        pipe_stdin: true,
        stdout: SupervisedStreamCapture::Drain,
        stderr: SupervisedStreamCapture::Tail { limit_bytes: 64 * 1024 },
        deadline: None,
        ..SupervisedProcessPolicy::default()
    };
    let mut child = SupervisedChild::spawn(&mut command, policy).map_err(|error| {
        process_supervision_failure("start professional picture encoder", error)
    })?;
    let observations = ExportRenderObservations { broadcast_qc_profile, initial_diagnostics };
    let render_outcome = if profile == ProfessionalDeliveryProfile::SmpteDcp2kFlat24 {
        let frame_contract = export_frame_contract(delivery);
        render_timeline_frames_with_sink(
            timeline,
            range,
            width,
            height,
            ExportAlphaMode::FlattenBlack,
            delivery,
            cancel,
            FrameSchedule::Queue(execution_gate),
            report,
            report_diagnostics,
            visual_session,
            observations,
            &mut |_index, canvas: &mut Vec<u8>| {
                let rgba = frame_contract
                    .to_rgba_f32(canvas)
                    .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
                let xyz = encode_linear_rec709_as_dcdm_xyz12le(&rgba)
                    .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
                child.write_owned(xyz, cancel).map(|_| ()).map_err(|error| {
                    process_supervision_failure("write DCDM XYZ picture pipe", error)
                })
            },
        )
    } else {
        write_timeline_frames(
            &mut child,
            timeline,
            range,
            width,
            height,
            ExportAlphaMode::FlattenBlack,
            delivery,
            cancel,
            execution_gate,
            report,
            report_diagnostics,
            visual_session,
            observations,
        )
    };
    if !matches!(render_outcome, JobExecutionResult::ReversibleWorkCompleted) {
        return Err(render_outcome);
    }
    let process = child.finish(cancel).map_err(|error| {
        process_supervision_failure("finish professional picture encoder", error)
    })?;
    if !process.status.success() {
        return Err(JobExecutionResult::Failed(format!(
            "professional picture encoder failed: {}",
            bounded_process_reason(&process)
        )));
    }
    Ok(output)
}

fn write_stereo_mca_labels(path: &Path, language: &str) -> Result<(), String> {
    let body = format!(
        "0\nchL, chan=0\nchR, chan=1\nsgST, lang={language}, mcaaudiocontentkind=PRM, mcaaudioelementkind=FCMP, mcatitle=Mondrian, mcatitleversion=1\n"
    );
    std::fs::write(path, body)
        .map_err(|error| format!("failed to write stereo MCA label contract: {error}"))
}

fn run_professional_tool(
    command: &mut impl mondrian_media::SupervisedCommand,
    operation: &str,
    cancel: &ExecutionCancellationToken,
) -> Result<(), JobExecutionResult> {
    run_professional_tool_capture(command, operation, cancel).map(|_| ())
}

fn run_professional_tool_capture(
    command: &mut impl mondrian_media::SupervisedCommand,
    operation: &str,
    cancel: &ExecutionCancellationToken,
) -> Result<String, JobExecutionResult> {
    let policy = SupervisedProcessPolicy {
        stdout: SupervisedStreamCapture::Head { limit_bytes: 2 * 1024 * 1024, reject_excess: true },
        stderr: SupervisedStreamCapture::Tail { limit_bytes: 2 * 1024 * 1024 },
        deadline: Some(Instant::now() + Duration::from_secs(6 * 60 * 60)),
        ..SupervisedProcessPolicy::default()
    };
    let output = run_supervised_command(command, None, policy, cancel)
        .map_err(|error| process_supervision_failure(operation, error))?;
    if !output.status.success() {
        return Err(JobExecutionResult::Failed(format!(
            "{operation} failed: {}",
            bounded_process_reason(&output)
        )));
    }
    let mut combined = output.stdout.clone();
    combined.extend_from_slice(&output.stderr);
    Ok(String::from_utf8_lossy(&combined).into_owned())
}

pub(crate) fn run_dcp_package_validator(
    command: &mut impl mondrian_media::SupervisedCommand,
    cancel: &ExecutionCancellationToken,
    deadline: Instant,
) -> Result<String, JobExecutionResult> {
    let policy = SupervisedProcessPolicy {
        stdout: SupervisedStreamCapture::Head { limit_bytes: 2 * 1024 * 1024, reject_excess: true },
        stderr: SupervisedStreamCapture::Head { limit_bytes: 2 * 1024 * 1024, reject_excess: true },
        deadline: Some(deadline),
        ..SupervisedProcessPolicy::default()
    };
    let output = run_supervised_command(command, None, policy, cancel)
        .map_err(|error| process_supervision_failure("DCP package verification", error))?;
    crate::professional_delivery::validate_dcp_verifier_output(&output).map_err(|reason| {
        JobExecutionResult::Failed(format!(
            "DCP package verification rejected: {reason}; {}",
            bounded_process_reason(&output)
        ))
    })
}

fn extract_imf_descriptor_xml(
    toolchain: &ProfessionalDeliveryToolchain,
    track: &Path,
    work: &Path,
    label: &str,
    cancel: &ExecutionCancellationToken,
) -> Result<String, JobExecutionResult> {
    std::fs::create_dir(work).map_err(|error| {
        JobExecutionResult::Failed(format!(
            "failed to create {label} Photon work directory: {error}"
        ))
    })?;
    let mut command = toolchain.photon_track_descriptor_command(track, work);
    let output = run_professional_tool_capture(
        &mut command,
        &format!("{label} Photon descriptor extraction"),
        cancel,
    )?;
    if !output.contains("No errors were detected in the IMFTrackFile") {
        return Err(JobExecutionResult::Failed(format!(
            "{label} Photon descriptor extraction did not return zero-error evidence"
        )));
    }
    let descriptor_path = work.join("EssenceDescriptor.xml");
    let metadata = std::fs::symlink_metadata(&descriptor_path).map_err(|error| {
        JobExecutionResult::Failed(format!(
            "failed to inspect {label} Photon descriptor: {error}"
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 2 * 1024 * 1024
    {
        return Err(JobExecutionResult::Failed(format!(
            "{label} Photon descriptor is not one bounded direct file"
        )));
    }
    std::fs::read_to_string(&descriptor_path).map_err(|error| {
        JobExecutionResult::Failed(format!("failed to read {label} Photon descriptor: {error}"))
    })
}

fn bounded_process_reason(output: &mondrian_media::SupervisedProcessOutput) -> String {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_else(|| format!("exit status {}", output.status))
}

fn find_bmx_track(root: &Path, prefix: &str) -> Result<(PathBuf, PackageAssetId), String> {
    let mut matches = Vec::new();
    for entry in std::fs::read_dir(root)
        .map_err(|error| format!("failed to inspect BMX output directory: {error}"))?
    {
        let entry = entry.map_err(|error| format!("failed to inspect BMX output: {error}"))?;
        let metadata = entry
            .metadata()
            .map_err(|error| format!("failed to inspect BMX output metadata: {error}"))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if metadata.is_file() && name.starts_with(prefix) && name.ends_with(".mxf") {
            let uuid = name
                .strip_prefix(prefix)
                .and_then(|value| value.strip_suffix(".mxf"))
                .and_then(|value| uuid::Uuid::parse_str(value).ok())
                .ok_or_else(|| format!("BMX output does not carry a parseable fp_uuid: {name}"))?;
            matches.push((entry.path(), PackageAssetId::from_uuid(uuid)));
        }
    }
    if matches.len() != 1 {
        return Err(format!(
            "expected exactly one BMX {prefix} Track File, found {}",
            matches.len()
        ));
    }
    Ok(matches.remove(0))
}

fn publish_professional_directory(
    staging: OwnedPublicationDirectory,
    final_output: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
) -> JobExecutionResult {
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Publishing, cancel) {
        return JobExecutionResult::Cancelled;
    }
    report(ExportProgress::publishing(0.995));
    let partial_output = staging.path().to_path_buf();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        if let Err(outcome) = preflight_timeline_visual_range_at_resolution(
            timeline,
            range,
            delivery.field_order,
            Resolution {
                width: delivery.resolution.width,
                height: delivery.resolution.height,
            },
            export_color_context,
            cancel,
            || execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel),
            &mut visual_session,
        ) {
            return outcome;
        }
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
        let mut expected_video_signal =
            match expected_export_video_signal(&timeline.sequence.settings, &delivery) {
                Ok(signal) => signal,
                Err(error) => return JobExecutionResult::Failed(error),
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
                let expected_audio = match &audio_input {
                    TimelineAudioInput::Disabled => None,
                    TimelineAudioInput::PcmFile { sample_rate, channel_layout, .. }
                    | TimelineAudioInput::Silent { sample_rate, channel_layout, .. } => {
                        match expected_audio_constraints(audio, *sample_rate, *channel_layout) {
                            Some(expected) => Some(expected),
                            None => {
                                return JobExecutionResult::Failed(
                                    "已启用的音频输出没有可证明的编码合同".to_string(),
                                );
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
                        range.total_frames as f64 * range.fps_den as f64
                            / range.fps_num.max(1) as f64,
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
                return JobExecutionResult::Failed(
                    "audio-stem package entered the visual export executor".to_owned(),
                );
            }
            ResolvedExportArtifactEncoding::ProfessionalDelivery { .. } => {
                return JobExecutionResult::Failed(
                    "professional delivery entered the generic visual export executor".to_owned(),
                );
            }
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
        let resident_qualification = if job.config.broadcast_qc.is_some() {
            Err(ExportResidentEncodeBlocker::BroadcastQcObservationRequired)
        } else if ordered_effects {
            Err(ExportResidentEncodeBlocker::SequentialCpuEffects)
        } else {
            qualify_resident_video_export(
                timeline,
                &delivery,
                job.config.preset.alpha_mode,
                resource_policy,
            )
        };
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
                    .arg("1:a:0")
                    .arg("-shortest");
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
                    .arg("1:a:0")
                    .arg("-shortest");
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
        // Resident admission requires progressive pictures. Preserve that
        // contract in the container even when HEVC omits picture-timing SEI.
        command.arg("-field_order").arg("progressive");
        match audio_input {
            TimelineAudioInput::PcmFile { .. } | TimelineAudioInput::Silent { .. } => {
                command.arg("-map").arg("1:a:0").arg("-shortest");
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

#[allow(clippy::too_many_arguments)]
fn try_execute_smart_render(
    job: &RenderJob,
    timeline: &TimelineExportSnapshot,
    delivery: &ResolvedExportDeliveryContract,
    range: TimelineRenderRange,
    audio_input: &TimelineAudioInput,
    validation_contract: &ProducedArtifactValidation,
    output_path: &Path,
    cancel: &ExecutionCancellationToken,
    execution_gate: &service::ExportExecutionGate,
    report: &mut dyn FnMut(ExportProgress),
) -> Result<Option<ExportSmartRenderEvidence>, JobExecutionResult> {
    if job.config.broadcast_qc.is_some() {
        return Ok(None);
    }
    if delivery.field_order != mondrian_core::timeline_data::FieldOrder::Progressive {
        tracing::debug!("Smart Render is not qualified for field-woven output");
        return Ok(None);
    }
    let selected_range = range.time_range().map_err(JobExecutionResult::Failed)?;
    let plan = match crate::smart_render::qualify_smart_render(
        &job.config,
        timeline,
        delivery,
        selected_range,
        range.total_frames,
    ) {
        Ok(plan) => plan,
        Err(blocker) => {
            tracing::debug!(
                ?blocker,
                "Smart Render eligibility rejected; using pixel render"
            );
            return Ok(None);
        }
    };
    let ResolvedExportArtifactEncoding::MediaFile { container, audio, .. } = &delivery.artifact
    else {
        return Ok(None);
    };
    let ProducedArtifactValidation::MediaFile(expectations) = validation_contract else {
        return Ok(None);
    };
    if !execution_gate.wait_at_boundary(ExportProgressPhase::Preparing, cancel) {
        return Err(JobExecutionResult::Cancelled);
    }
    let source_packets = match mondrian_media::capture_video_packet_identity_cancellable(
        &plan.path,
        Some(plan.video_stream_index),
        cancel,
    ) {
        Ok(identity) if identity.first_packet_is_key => identity,
        Ok(_) => {
            tracing::debug!(
                asset_id = %plan.asset_id,
                "Smart Render source does not begin on an independently decodable packet"
            );
            return Ok(None);
        }
        Err(mondrian_media::VideoPacketIdentityError::Canceled) => {
            return Err(JobExecutionResult::Cancelled);
        }
        Err(error) => {
            tracing::debug!(%error, "Smart Render source packet identity unavailable");
            return Ok(None);
        }
    };
    let current_fingerprint = MediaFileFingerprint::capture(&plan.path);
    if current_fingerprint != plan.source_fingerprint {
        tracing::debug!(
            asset_id = %plan.asset_id,
            expected = ?plan.source_fingerprint,
            actual = ?current_fingerprint,
            "Smart Render source revision changed before remux"
        );
        return Ok(None);
    }

    let mut command = mondrian_media::ffmpeg_command()
        .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
    let resource_policy = execution_gate.resource_policy();
    apply_external_filter_thread_args(&mut command, resource_policy);
    apply_external_codec_thread_args(&mut command, resource_policy);
    command
        .arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&plan.path);
    match audio_input {
        TimelineAudioInput::PcmFile { path, sample_rate, channel_layout, .. } => {
            let Some(layout) = ffmpeg_audio_channel_layout(*channel_layout) else {
                return Ok(None);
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
                return Ok(None);
            };
            apply_external_codec_thread_args(&mut command, resource_policy);
            command.arg("-f").arg("lavfi").arg("-i").arg(format!(
                "anullsrc=channel_layout={layout}:sample_rate={sample_rate},atrim=end_sample={}",
                analysis.sample_frames
            ));
        }
        TimelineAudioInput::Disabled => {}
    }
    command
        .arg("-map")
        .arg(format!("0:{}", plan.video_stream_index))
        .arg("-c:v")
        .arg("copy");
    match audio_input {
        TimelineAudioInput::PcmFile { .. } | TimelineAudioInput::Silent { .. } => {
            command.arg("-map").arg("1:a:0").arg("-shortest");
            apply_audio_codec_args(&mut command, audio);
        }
        TimelineAudioInput::Disabled => {
            command.arg("-an");
        }
    }
    apply_external_codec_thread_args(&mut command, resource_policy);
    command.arg("-f").arg(container_format(container)).arg(output_path);

    if !execution_gate.wait_at_boundary(ExportProgressPhase::Encoding, cancel) {
        return Err(JobExecutionResult::Cancelled);
    }
    report(ExportProgress::encoding(0.90));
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
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            tracing::debug!(
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "Smart Render remux failed; using pixel render"
            );
            return Ok(None);
        }
        Err(error) if error.has_cleanup_failure() => {
            return Err(process_supervision_failure("Smart Render remux", error));
        }
        Err(_) if cancel.is_canceled() => return Err(JobExecutionResult::Cancelled),
        Err(error) => {
            tracing::debug!(%error, "Smart Render remux supervision failed");
            return Ok(None);
        }
    };
    drop(output);
    let copied_packets = match mondrian_media::capture_video_packet_identity_cancellable(
        output_path,
        None,
        cancel,
    ) {
        Ok(identity) => identity,
        Err(mondrian_media::VideoPacketIdentityError::Canceled) => {
            return Err(JobExecutionResult::Cancelled);
        }
        Err(error) => {
            tracing::debug!(%error, "Smart Render output packet identity unavailable");
            return Ok(None);
        }
    };
    if source_packets.packet_count != copied_packets.packet_count
        || source_packets.payload_bytes != copied_packets.payload_bytes
        || source_packets.payload_digest != copied_packets.payload_digest
    {
        tracing::debug!(
            source_packets = source_packets.packet_count,
            output_packets = copied_packets.packet_count,
            "Smart Render packet identity changed during remux"
        );
        return Ok(None);
    }
    if !smart_render_validation_allows_completion(
        validate_export_output_cancellable(output_path, expectations, cancel),
        cancel,
    )? {
        return Ok(None);
    }
    if let Err(reason) = validate_snapshot_media_revisions(timeline) {
        tracing::debug!(%reason, "Smart Render source revision changed before completion");
        return Ok(None);
    }
    Ok(Some(ExportSmartRenderEvidence {
        source_asset_id: plan.asset_id,
        packet_count: source_packets.packet_count,
        payload_bytes: source_packets.payload_bytes,
        packet_identity_verified: true,
    }))
}

fn validation_failure_prevents_fallback(error: &crate::validator::ExportValidationError) -> bool {
    match error {
        crate::validator::ExportValidationError::CommandAdmission(_) => true,
        crate::validator::ExportValidationError::Process { source, .. } => {
            source.has_cleanup_failure()
        }
        crate::validator::ExportValidationError::ProbeOutput { output, .. } => {
            !output.cleanup.all_resources_released()
        }
        _ => false,
    }
}

fn smart_render_validation_allows_completion(
    result: Result<crate::validator::ExportOutputProbe, crate::validator::ExportValidationError>,
    cancel: &ExecutionCancellationToken,
) -> Result<bool, JobExecutionResult> {
    match result {
        Ok(_) => Ok(true),
        Err(error) if validation_failure_prevents_fallback(&error) => {
            Err(JobExecutionResult::Failed(error.to_string()))
        }
        Err(_) if cancel.is_canceled() => Err(JobExecutionResult::Cancelled),
        Err(error) => {
            tracing::debug!(%error, "Smart Render output contract validation failed");
            Ok(false)
        }
    }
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
    cancel: &ExecutionCancellationToken,
    mut allow_next_frame: impl FnMut() -> bool,
    visual_session: &mut ExportVisualRenderSession,
) -> Result<(), JobExecutionResult> {
    let mut sequential = mondrian_effects::EffectSequentialRenderPreflight::default();
    let mut independent_cpu_peak = (range.total_frames > 1
        && field_order == mondrian_core::timeline_data::FieldOrder::Progressive)
        .then_some(0_u64);
    let mut direct_cpu_range = range.total_frames >= native_image_ranges::MIN_FRAMES;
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
            let materialization_bytes = closure
                .conservative_cpu_materialization_active_bytes()
                .map_err(|error| JobExecutionResult::Failed(error.to_string()))?;
            independent_cpu_peak = independent_cpu_peak
                .filter(|_| {
                    closure.nodes().iter().all(|node| node.evaluation().payload().is_empty())
                        && closure.permits_independent_cpu_owners()
                })
                .map(|peak| peak.max(materialization_bytes));
            direct_cpu_range = direct_cpu_range
                && independent_cpu_peak.is_some()
                && native_image_ranges::direct_cpu_filter(&closure)
                && !(visual_session.resource_policy.opportunistic_gpu_acceleration
                    && prepared_export_visual_closure_supports_gpu(
                        &closure,
                        &timeline.media,
                        &mut visual_session.composite_scratch,
                    ));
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
    Ok(())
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
    ) -> Result<Vec<u8>, crate::frame_contract::ExportFramePackingError> {
        if self.associated_alpha {
            ExportFrameContract::pack_associated_gbra_f32(rgba, alpha)
        } else {
            self.frame.pack_rgba_f32(rgba)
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
    let mut canvas = vec![0u8; frame_contract.canvas_len(width, height)];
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
        let render_result = match samples {
            mondrian_renderer::picture_sampling::ProgramPictureSamples::Progressive(_) => {
                let timeline_frame = match range.evaluation_frame(index) {
                    Ok(frame) => frame,
                    Err(error) => return JobExecutionResult::Failed(error),
                };
                render_timeline_frame_into_with_session_cancellable(
                    timeline,
                    timeline_frame,
                    width,
                    height,
                    alpha_mode,
                    root_color_context.clone(),
                    delivery_pixels,
                    &mut canvas,
                    Some(&mut frame_color_counts),
                    Some(&mut frame_stage_diagnostics),
                    Some(&mut frame_composite_diagnostics),
                    Some(&mut diagnostics.color),
                    visual_session,
                    cancel,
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
                let render_first = render_timeline_sample_into_with_session_cancellable(
                    timeline,
                    first.position(),
                    width,
                    height,
                    alpha_mode,
                    root_color_context.clone(),
                    delivery_pixels,
                    &mut first_field_canvas,
                    Some(&mut frame_color_counts),
                    Some(&mut frame_stage_diagnostics),
                    Some(&mut frame_composite_diagnostics),
                    Some(&mut diagnostics.color),
                    visual_session,
                    cancel,
                );
                render_first
                    .and_then(|()| {
                        render_timeline_sample_into_with_session_cancellable(
                            timeline,
                            second.position(),
                            width,
                            height,
                            alpha_mode,
                            root_color_context.clone(),
                            delivery_pixels,
                            &mut second_field_canvas,
                            Some(&mut frame_color_counts),
                            Some(&mut frame_stage_diagnostics),
                            Some(&mut frame_composite_diagnostics),
                            Some(&mut diagnostics.color),
                            visual_session,
                            cancel,
                        )
                    })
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
    render_timeline_frame_into_with_session_cancellable(
        timeline,
        timeline_frame,
        width,
        height,
        alpha_mode,
        color_context,
        delivery_pixels,
        canvas,
        input_color_counts,
        stage_diagnostics,
        composite_diagnostics,
        export_diagnostics,
        visual_session,
        &ExecutionCancellationToken::new(),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_timeline_frame_into_with_session_cancellable(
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
    cancellation: &ExecutionCancellationToken,
) -> Result<(), String> {
    render_timeline_sample_into_with_session_cancellable(
        timeline,
        FramePosition::new(timeline_frame, timeline.sequence.time_base()),
        width,
        height,
        alpha_mode,
        color_context,
        delivery_pixels,
        canvas,
        input_color_counts,
        stage_diagnostics,
        composite_diagnostics,
        export_diagnostics,
        visual_session,
        cancellation,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_timeline_sample_into_with_session_cancellable(
    timeline: &TimelineExportSnapshot,
    timeline_position: FramePosition,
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
    cancellation: &ExecutionCancellationToken,
) -> Result<(), String> {
    let required_len = delivery_pixels.frame.canvas_len(width, height);
    if canvas.len() != required_len {
        canvas.resize(required_len, 0);
    }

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

    render_sequence_sample_into(
        timeline,
        &mut render_context,
        &timeline.sequence,
        timeline_position,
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
    temporal_working_sources: ExportTemporalWorkingSources,
    prepared_visual: PreparedTimelineVisualSnapshot,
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
            temporal_working_sources: ExportTemporalWorkingSources {
                max_bytes: resource_policy.temporal_working_source_bytes,
                retained: VecDeque::new(),
            },
            prepared_visual: prepared_visual.clone(),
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
    #[allow(clippy::too_many_arguments)]
    fn new(
        asset_id: AssetId,
        dependency: &crate::preset::ExportMediaDependency,
        source_sample: mondrian_core::SourceSampleTarget,
        source_contract: PreviewSourceColorContract,
        preparation_intent: SourceFramePreparationIntent,
        alpha_interpretation: AlphaInterpretation,
        decode_resolution: Resolution,
        source_resolution: Resolution,
        picture_geometry: ResolvedPictureGeometry,
    ) -> Result<Self, String> {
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
            source_sample,
            source_contract,
            alpha_interpretation,
            preparation_intent,
            decode_resolution,
            source_resolution,
            picture_geometry,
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

type PreparedExportVisualClosure =
    PreparedVisualFrameClosure<Vec<PreparedExportHeterogeneousElement>>;

enum PreparedExportVisualOutput {
    Root,
    NestedCpu(CpuColorFrame),
    NestedGpu(GpuColorFrameHandle),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportPreparedVisualMode {
    Cpu,
    Gpu,
}

type ExportNodeInputs<'a> = PreparedVisualExecutionNodeInputs<
    'a,
    Vec<PreparedExportHeterogeneousElement>,
    PreparedExportVisualOutput,
>;

struct ExportPreparedVisualAdapter<'context, 'resources, 'target> {
    context: &'context mut ExportFrameRenderContext<'resources>,
    root_target: Option<SequenceRenderTarget<'target>>,
    mode: ExportPreparedVisualMode,
}

impl PreparedVisualExecutionAdapter<Vec<PreparedExportHeterogeneousElement>>
    for ExportPreparedVisualAdapter<'_, '_, '_>
{
    type Output = PreparedExportVisualOutput;
    type Error = String;

    fn materialize_node(
        &mut self,
        inputs: ExportNodeInputs<'_>,
    ) -> Result<Self::Output, Self::Error> {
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

        let inbound = inputs.inbound_binding().ok_or_else(|| {
            format!(
                "prepared export nested node {} has no inbound binding",
                inputs.node().id().index()
            )
        })?;
        if self.mode == ExportPreparedVisualMode::Gpu {
            let output = render_prepared_visual_node_gpu(self.context, &inputs, false)?;
            let parent_working = inbound.parent_working_color_space();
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
        let parent_working = inbound.parent_working_color_space();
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
) -> Result<&PreparedVisualFrameNode<Vec<PreparedExportHeterogeneousElement>>, String> {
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

fn prepare_export_visual_frame_closure(
    timeline: &TimelineExportSnapshot,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
    root_sequence: &mondrian_timeline::sequence::Sequence,
    root_position: FramePosition,
    root_resolution: Resolution,
    root_color_context: ProgramColorContext,
    intent: TimelineVisualExecutionIntent,
    mut sequential: Option<&mut mondrian_effects::EffectSequentialRenderPreflight>,
) -> Result<PreparedExportVisualClosure, String> {
    let visual_session = std::cell::RefCell::new(visual_session);
    let closure = prepare_visual_frame_closure(
        PreparedVisualFrameClosureRequest {
            root_sequence,
            sequences: &timeline.sequences,
            root_position,
            root_resolution,
            root_color_context,
            child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
        },
        |sequence| visual_session.borrow_mut().prepare_program(sequence),
        |program, position, resolution, _color_context, _normalized_preview_resolution_scale| {
            if cancellation.is_canceled() {
                return Err("export visual execution canceled".to_owned());
            }
            let mut visual_session = visual_session.borrow_mut();
            let effect_execution_generation = visual_session.effect_execution_generation;
            let extent = EffectFrameExtent::new(resolution.width, resolution.height);
            let prepared_frame = visual_session
                .composite_scratch
                .prepare_timeline_frame_execution(
                    program.as_ref(),
                    TimelineFrameExecutionRequest::new(
                        intent.evaluation_request(position),
                        effect_execution_generation,
                        EffectExecutionContinuity::Discontinuous,
                        extent,
                        extent.full_frame_roi(),
                        cancellation.clone(),
                    ),
                )
                .map_err(|error| error.to_string())?;
            for batch in prepared_frame.batches() {
                if batch.graph().image_scale_requirement()
                    == mondrian_effects::EffectImageScaleRequirement::Unit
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
                    Vec::new(),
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
                    TimelineRenderPlanElement::Media(layer) => {
                        (layer.placement, &layer.effect_graph)
                    }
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
            Ok(PreparedVisualFrameEvaluation::new(
                prepared_frame,
                heterogeneous,
            ))
        },
    )
    .map_err(|error| error.to_string())?;
    let visual_session = visual_session.into_inner();
    let scratch = &visual_session.composite_scratch;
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
    Ok(closure)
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
            .ok_or("ordered Export source working set overflowed")?;
        source_peak = source_peak.max(peak);
    }
    let active = closure
        .conservative_cpu_materialization_active_bytes()
        .map_err(|error| error.to_string())?
        .checked_add(source_peak)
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

#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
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
    target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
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
    )?;
    let materialization_bytes = closure
        .conservative_cpu_materialization_active_bytes()
        .map_err(|error| error.to_string())?;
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
            &closure,
            context.media,
            &mut context.visual_session.composite_scratch,
        );
    let cpu_float_supported = prepared_export_visual_closure_supports_cpu_float(&closure);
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
    let mode = if use_gpu {
        ExportPreparedVisualMode::Gpu
    } else {
        ExportPreparedVisualMode::Cpu
    };
    let mut adapter = ExportPreparedVisualAdapter { context, root_target: Some(target), mode };
    match execute_prepared_visual_closure(&closure, &mut adapter) {
        Ok(PreparedExportVisualOutput::Root) => Ok(()),
        Ok(PreparedExportVisualOutput::NestedCpu(_) | PreparedExportVisualOutput::NestedGpu(_)) => {
            Err("prepared export execution returned a nested frame for the root".to_owned())
        }
        Err(PreparedVisualExecutionError::Structure(error)) => Err(format!(
            "prepared export visual execution failed closed: {error}"
        )),
        Err(PreparedVisualExecutionError::Adapter(error)) => Err(error),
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
        .execution_envelope()
        .admit_single_frame_backend(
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
        node.evaluation().payload().is_empty()
            && node.evaluation().temporal_batches().is_empty()
            && node
                .evaluation()
                .plan()
                .elements
                .iter()
                .all(|element| prepared_export_element_supports_gpu(element, media, scratch))
    })
}

fn prepared_export_element_supports_gpu(
    element: &TimelineRenderPlanElement,
    media: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    scratch: &mut TimelineCompositeScratch,
) -> bool {
    let graph_supported = |graph: &Arc<mondrian_effects::CompiledEffectGraph>,
                           scratch: &mut TimelineCompositeScratch| {
        scratch.get_or_lower_effect_gpu_plan(graph).is_ok()
    };
    match element {
        TimelineRenderPlanElement::RegisteredTransition(_) => false,
        TimelineRenderPlanElement::Media(layer) => {
            prepared_export_media_supports_gpu(layer, media, scratch)
        }
        TimelineRenderPlanElement::BasicTitle(title) => {
            graph_supported(&title.effect_graph, scratch)
        }
        TimelineRenderPlanElement::NestedSequence(nested) => {
            graph_supported(&nested.effect_graph, scratch)
        }
        TimelineRenderPlanElement::SolidColor(solid) => {
            graph_supported(&solid.effect_graph, scratch)
        }
        TimelineRenderPlanElement::Adjustment(adjustment) => {
            graph_supported(&adjustment.effect_graph, scratch)
        }
        TimelineRenderPlanElement::TimelineGrade(grade) => {
            graph_supported(&grade.effect_graph, scratch)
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
    // The Float RGB decoder may retain an associated channel. A probe proves
    // its storage layout, while actual association is a decoded-frame fact.
    // Until the compositor consumes associated RGB, select the same prepared
    // CPU graph up front for these inputs and decode only once.
    let may_carry_associated_alpha = matches!(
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
    });
    !may_carry_associated_alpha && scratch.get_or_lower_effect_gpu_plan(&layer.effect_graph).is_ok()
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
            scratch.get_or_lower_effect_gpu_plan(&title.effect_graph).is_ok()
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            scratch.get_or_lower_effect_gpu_plan(&nested.effect_graph).is_ok()
        }
        TimelineTransitionInputPlan::SolidColor(solid) => {
            scratch.get_or_lower_effect_gpu_plan(&solid.effect_graph).is_ok()
        }
    }
}

fn render_prepared_visual_node_gpu_into(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    let flatten_black = matches!(
        &target,
        SequenceRenderTarget::Deliverable(_) | SequenceRenderTarget::Resident(_)
    ) && context.alpha_mode == ExportAlphaMode::FlattenBlack;
    let output = render_prepared_visual_node_gpu(context, inputs, flatten_black)?;
    match target {
        SequenceRenderTarget::Deliverable(canvas) => {
            finish_export_gpu_visual_output(context, inputs.node().color_context(), output, canvas)
        }
        SequenceRenderTarget::Resident(resident) => finish_export_gpu_visual_output_resident(
            context,
            inputs.node().color_context(),
            ExportGpuBoundaryInput::Gpu(&output),
            resident,
        ),
        SequenceRenderTarget::Working(_) => {
            Err("GPU visual root requires an output-boundary target".to_owned())
        }
    }
}

fn render_prepared_visual_node_gpu(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    flatten_black: bool,
) -> Result<GpuColorFrameHandle, String> {
    if context.cancellation.is_canceled() {
        return Err("export GPU visual execution canceled".to_owned());
    }
    let node = inputs.node();
    let materialization = node.materialization_contract();
    let author_resolution = materialization.author_resolution();
    let resolution = node.execution_resolution();
    let Resolution { width, height } = resolution;
    let color_context = node.color_context().clone();
    let render_plan = node.evaluation().plan();
    if !node.evaluation().payload().is_empty() || !node.evaluation().temporal_batches().is_empty() {
        return Err(
            "heterogeneous or temporal work escaped Export GPU visual preflight".to_owned(),
        );
    }

    let mut decode_cache = HashMap::<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>::with_capacity(
        render_plan.len().saturating_mul(2),
    );
    let mut decoded_media =
        std::iter::repeat_with(|| None).take(render_plan.len()).collect::<Vec<_>>();
    let mut title_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<ResolvedExportTitle>>>();
    let mut nested_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<GpuColorFrameHandle>>>();

    for (index, element) in render_plan.elements.iter().enumerate() {
        match element {
            TimelineRenderPlanElement::Media(media) => {
                decoded_media[index] = Some(decode_export_media_plan(
                    context.media,
                    media,
                    Some(resolution),
                    &color_context,
                    &mut decode_cache,
                    context.input_color_counts.as_deref_mut(),
                    context.stage_diagnostics.as_deref_mut(),
                    context.visual_session,
                    context.cancellation,
                    ExportDecodedSourceRoute::GpuInput,
                )?);
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                title_media[index] = Some(render_export_basic_title_plan(
                    context.visual_session,
                    materialization,
                    title,
                    width,
                    height,
                    color_context.working_color_space(),
                )?);
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                nested_media[index] = Some(prepared_export_nested_gpu_output(
                    inputs,
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?);
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::CrossDissolve(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }

    let mut gpu_elements =
        Vec::with_capacity(render_plan.len().saturating_add(usize::from(flatten_black)));
    if flatten_black {
        gpu_elements.push(GpuVisualFrameElement::Source(Box::new(
            GpuVisualSourceLayer {
                source: GpuVisualFrameSource::Solid(mondrian_core::Color::BLACK),
                opacity: 1.0,
                blend_mode: mondrian_core::BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &identity_compiled_effect_graph().ok_or_else(|| {
                        "renderer could not prepare the identity Effect graph".to_owned()
                    })?,
                )?,
                frame_seed: 0,
            },
        )));
    }

    for (index, element) in render_plan.elements.iter().enumerate() {
        let gpu_element = match element {
            TimelineRenderPlanElement::Media(media) => {
                let decoded = decoded_media[index].as_ref().ok_or_else(|| {
                    "GPU media plan was not resolved before compositing".to_owned()
                })?;
                let transform = project_export_picture_affine(
                    media.transform,
                    decoded.picture_geometry.source_to_display_affine(),
                    decoded.source_resolution,
                    decoded.extent(),
                    author_resolution,
                    resolution,
                    "GPU media",
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: decoded.gpu_source()?,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &media.effect_graph,
                    )?,
                    frame_seed: media.frame_seed,
                }))
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                let resolved = title_media[index].as_ref().ok_or_else(|| {
                    "GPU Basic Title plan was not resolved before compositing".to_owned()
                })?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: export_gpu_cpu_source(&resolved.frame, false),
                    opacity: title.opacity,
                    blend_mode: title.blend_mode,
                    transform: resolved.transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &title.effect_graph,
                    )?,
                    frame_seed: title.frame_seed,
                }))
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                let frame = nested_media[index].as_ref().ok_or_else(|| {
                    "GPU nested Sequence plan was not resolved before compositing".to_owned()
                })?;
                let child_id = export_nested_child(
                    inputs.closure(),
                    node.id(),
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?;
                let source_resolution =
                    export_visual_node(inputs.closure(), child_id)?.author_resolution();
                let descriptor = frame.descriptor();
                let transform = project_export_affine(
                    nested.transform,
                    source_resolution,
                    Resolution { width: descriptor.width, height: descriptor.height },
                    author_resolution,
                    resolution,
                    "GPU nested Sequence",
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: GpuVisualFrameSource::GpuWorking(frame.clone()),
                    opacity: nested.opacity,
                    blend_mode: nested.blend_mode,
                    transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &nested.effect_graph,
                    )?,
                    frame_seed: nested.frame_seed,
                }))
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                let transform = project_export_affine(
                    solid.transform,
                    author_resolution,
                    resolution,
                    author_resolution,
                    resolution,
                    "GPU solid color",
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: GpuVisualFrameSource::Solid(solid.color),
                    opacity: solid.opacity,
                    blend_mode: solid.blend_mode,
                    transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &solid.effect_graph,
                    )?,
                    frame_seed: solid.frame_seed,
                }))
            }
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                GpuVisualFrameElement::Adjustment {
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &adjustment.effect_graph,
                    )?,
                    opacity: adjustment.opacity,
                    blend_policy: adjustment.blend_policy,
                    frame_seed: adjustment.frame_seed,
                }
            }
            TimelineRenderPlanElement::TimelineGrade(grade) => GpuVisualFrameElement::Adjustment {
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &grade.effect_graph,
                )?,
                opacity: 1.0,
                blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                frame_seed: grade.frame_seed,
            },
            TimelineRenderPlanElement::RegisteredTransition(_) => {
                return Err(
                    "registered Transition requires its declared CPU Float32 compositor".into(),
                );
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                GpuVisualFrameElement::CrossDissolve {
                    left: lower_export_gpu_transition_input(
                        context,
                        inputs,
                        materialization,
                        resolution,
                        &color_context,
                        &transition.left,
                        &mut decode_cache,
                    )?,
                    right: lower_export_gpu_transition_input(
                        context,
                        inputs,
                        materialization,
                        resolution,
                        &color_context,
                        &transition.right,
                        &mut decode_cache,
                    )?,
                    progress: transition.progress as f32,
                }
            }
        };
        gpu_elements.push(gpu_element);
    }

    let record = context.visual_session.gpu_output.record_visual_node(
        GpuVisualFrameRequest {
            width,
            height,
            working_color_space: color_context.working_color_space(),
            color_engine: color_context.engine().clone(),
            elements: &gpu_elements,
        },
        context.cancellation,
    )?;
    for element in &gpu_elements {
        match element {
            GpuVisualFrameElement::Source(source) => {
                context.visual_session.record_native_source_execution(&source.source);
            }
            GpuVisualFrameElement::CrossDissolve { left, right, .. } => {
                for input in [left, right] {
                    if let GpuVisualTransitionInput::Source(source) = input {
                        context.visual_session.record_native_source_execution(&source.source);
                    }
                }
            }
            GpuVisualFrameElement::Adjustment { .. } => {}
        }
    }
    if flatten_black
        && record.output.descriptor().alpha != mondrian_renderer::ColorFrameAlpha::Opaque
    {
        return Err(format!(
            "GPU visual flatten-black output did not prove opaque alpha: {:?}",
            record.output.descriptor().alpha
        ));
    }
    match context.visual_session.visual_diagnostics.gpu_visual_working_float_decision {
        Some(existing) if existing != record.working_float_decision => {
            return Err("Export GPU visual nodes disagreed on working-float policy".to_owned());
        }
        Some(_) => {}
        None => {
            context.visual_session.visual_diagnostics.gpu_visual_working_float_decision =
                Some(record.working_float_decision);
        }
    }
    context.visual_session.visual_diagnostics.gpu_visual_nodes_completed = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_nodes_completed
        .saturating_add(1);
    context.visual_session.visual_diagnostics.gpu_visual_compact_yuv_sources = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_compact_yuv_sources
        .saturating_add(record.compact_yuv_sources);
    if !inputs.is_root() {
        context.visual_session.visual_diagnostics.gpu_visual_nested_outputs = context
            .visual_session
            .visual_diagnostics
            .gpu_visual_nested_outputs
            .saturating_add(1);
    }
    context.visual_session.visual_diagnostics.gpu_visual_data_texture_uploads = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_data_texture_uploads
        .saturating_add(record.compositing_diagnostics.data_texture_uploads);
    let active = record.active_working_set.total();
    context.visual_session.visual_diagnostics.gpu_visual_peak_active_bytes = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_peak_active_bytes
        .max(active.bytes);
    context.visual_session.visual_diagnostics.gpu_visual_peak_active_textures = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_peak_active_textures
        .max(active.textures);
    if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
        diagnostics.accumulate(record.color_stage_diagnostics);
    }
    if let Some(diagnostics) = context.composite_diagnostics.as_deref_mut() {
        diagnostics.accumulate(TimelineCompositeDiagnostics {
            elements: render_plan.len() as u64,
            float_linear_composites: 1,
            effect_gpu_executed: gpu_elements.len() as u64,
            ..TimelineCompositeDiagnostics::default()
        });
    }
    Ok(record.output)
}

fn export_gpu_cpu_source(frame: &CpuColorFrame, is_data_texture: bool) -> GpuVisualFrameSource {
    if is_data_texture {
        GpuVisualFrameSource::DataTexture(Arc::new(frame.clone()))
    } else {
        GpuVisualFrameSource::Working(Arc::new(frame.clone()))
    }
}

fn lower_export_gpu_effect_plan(
    visual_session: &mut ExportVisualRenderSession,
    graph: &Arc<mondrian_effects::CompiledEffectGraph>,
) -> Result<Arc<mondrian_effects::CompiledEffectGpuPlan>, String> {
    visual_session
        .composite_scratch
        .get_or_lower_effect_gpu_plan(graph)
        .map_err(|blocker| format!("Effect graph escaped Export GPU preflight: {blocker:?}"))
}

#[allow(clippy::too_many_arguments)]
fn lower_export_gpu_transition_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    resolution: Resolution,
    color_context: &ProgramColorContext,
    plan: &TimelineTransitionInputPlan,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<GpuVisualTransitionInput, String> {
    let author_resolution = materialization.author_resolution();
    let Resolution { width, height } = resolution;
    Ok(match plan {
        TimelineTransitionInputPlan::Transparent => GpuVisualTransitionInput::Transparent,
        TimelineTransitionInputPlan::Media(media) => {
            let decoded = decode_export_media_plan(
                context.media,
                media,
                Some(resolution),
                color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                ExportDecodedSourceRoute::GpuInput,
            )?;
            let transform = project_export_picture_affine(
                media.transform,
                decoded.picture_geometry.source_to_display_affine(),
                decoded.source_resolution,
                decoded.extent(),
                author_resolution,
                resolution,
                "GPU Transition media",
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: decoded.gpu_source()?,
                opacity: media.opacity,
                blend_mode: media.blend_mode,
                transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &media.effect_graph,
                )?,
                frame_seed: media.frame_seed,
            }))
        }
        TimelineTransitionInputPlan::BasicTitle(title) => {
            let resolved = render_export_basic_title_plan(
                context.visual_session,
                materialization,
                title,
                width,
                height,
                color_context.working_color_space(),
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: export_gpu_cpu_source(&resolved.frame, false),
                opacity: title.opacity,
                blend_mode: title.blend_mode,
                transform: resolved.transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &title.effect_graph,
                )?,
                frame_seed: title.frame_seed,
            }))
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            let frame = prepared_export_nested_gpu_output(
                inputs,
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let child_id = export_nested_child(
                inputs.closure(),
                inputs.node().id(),
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let source_resolution =
                export_visual_node(inputs.closure(), child_id)?.author_resolution();
            let descriptor = frame.descriptor();
            let transform = project_export_affine(
                nested.transform,
                source_resolution,
                Resolution { width: descriptor.width, height: descriptor.height },
                author_resolution,
                resolution,
                "GPU Transition nested Sequence",
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: GpuVisualFrameSource::GpuWorking(frame),
                opacity: nested.opacity,
                blend_mode: nested.blend_mode,
                transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &nested.effect_graph,
                )?,
                frame_seed: nested.frame_seed,
            }))
        }
        TimelineTransitionInputPlan::SolidColor(solid) => {
            let transform = project_export_affine(
                solid.transform,
                author_resolution,
                resolution,
                author_resolution,
                resolution,
                "GPU Transition solid color",
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: GpuVisualFrameSource::Solid(solid.color),
                opacity: solid.opacity,
                blend_mode: solid.blend_mode,
                transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &solid.effect_graph,
                )?,
                frame_seed: solid.frame_seed,
            }))
        }
    })
}

fn finish_export_gpu_visual_output(
    context: &mut ExportFrameRenderContext<'_>,
    color_context: &ProgramColorContext,
    output: GpuColorFrameHandle,
    canvas: &mut Vec<u8>,
) -> Result<(), String> {
    let boundary = export_delivery_output_boundary(color_context, context.delivery_pixels)?;
    if color_context.output_tone_map()
        && boundary.ocio_display_view().is_none()
        && let Some(diagnostics) = context.export_diagnostics.as_deref_mut()
    {
        diagnostics.record_output_transform_issue(
            ExportOutputTransformIssueReason::ToneMapRequestedWithoutExportViewTransform,
        );
    }
    let attempt = context
        .visual_session
        .gpu_output
        .execute_gpu_frame(
            &output,
            &boundary,
            context.delivery_pixels,
            context.cancellation,
        )
        .map_err(|error| match error {
            ExportGpuOutputExecutionError::Canceled => {
                "export GPU visual output readback canceled".to_owned()
            }
            ExportGpuOutputExecutionError::DeviceTimedOut => {
                "export GPU visual output readback timed out".to_owned()
            }
            ExportGpuOutputExecutionError::Fallback(reason) => {
                format!("export GPU visual output failed closed: {reason:?}")
            }
            ExportGpuOutputExecutionError::Packing(error) => {
                format!("export GPU visual output cannot enter the declared FFmpeg pipe: {error}")
            }
        })?;
    context.visual_session.visual_diagnostics.gpu_visual_output_readbacks = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_output_readbacks
        .saturating_add(1);
    if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
        diagnostics.accumulate(attempt.stage_diagnostics);
    }
    if let Some(diagnostics) = context.export_diagnostics.as_deref_mut() {
        diagnostics.record_export_output_boundary(
            1,
            0,
            ExportGpuOutputFallbackBreakdown::default(),
        );
    }
    *canvas = attempt.pipe_bytes;
    Ok(())
}

fn finish_export_gpu_visual_output_resident(
    context: &mut ExportFrameRenderContext<'_>,
    color_context: &ProgramColorContext,
    input: ExportGpuBoundaryInput<'_>,
    resident: &mut Option<GpuResidentEncoderInputLease>,
) -> Result<(), String> {
    if context.delivery_pixels.legalizer.is_active() {
        return Err(
            "resident encode requires GPU legalizer lowering; CPU legalizer is active".to_owned(),
        );
    }
    let boundary = export_delivery_output_boundary(color_context, context.delivery_pixels)?;
    let attempt = context
        .visual_session
        .gpu_output
        .execute_resident(
            input,
            &boundary,
            context.delivery_pixels.frame.gpu_boundary_texture_format(),
            context.cancellation,
        )
        .map_err(|error| format!("resident export output boundary failed: {error:?}"))?;
    if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
        diagnostics.accumulate(attempt.stage_diagnostics);
    }
    *resident = Some(attempt.source);
    Ok(())
}

fn render_prepared_visual_node_into(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    mut target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    if context.cancellation.is_canceled() {
        return Err("export visual execution canceled".to_owned());
    }
    let closure = inputs.closure();
    let node = inputs.node();
    let node_id = node.id();
    let materialization = node.materialization_contract();
    let author_resolution = materialization.author_resolution();
    let resolution = node.execution_resolution();
    let color_context = node.color_context().clone();
    let Resolution { width, height } = resolution;
    let media_dependencies = context.media;

    let frame_contract = context.delivery_pixels.frame;
    if let SequenceRenderTarget::Deliverable(canvas) = &mut target {
        let required_len = frame_contract.canvas_len(width, height);
        if canvas.len() != required_len {
            canvas.resize(required_len, 0);
        }
    }

    let render_plan = node.evaluation().plan();
    if render_plan.is_empty() {
        finish_empty_sequence_target(
            &mut target,
            frame_contract,
            width,
            height,
            color_context.working_color_space(),
            materialization.image_sampling(resolution).map_err(|error| error.to_string())?,
            context.alpha_mode,
        );
        return Ok(());
    }
    let temporal_batches = node.evaluation().temporal_batches();
    let heterogeneous = node.evaluation().payload();
    let decode_limit = context.visual_session.cpu_media_decode_limit(resolution);

    let mut decode_cache = HashMap::<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>::with_capacity(
        render_plan.len().saturating_mul(2),
    );
    let temporal_generation = context.visual_session.effect_execution_generation;
    context
        .visual_session
        .composite_scratch
        .bind_effect_execution_generation(temporal_generation);
    let temporal_layers =
        resolve_export_temporal_batches(context, inputs, temporal_batches, &mut decode_cache)?;
    let mut decoded_media =
        std::iter::repeat_with(|| None).take(render_plan.len()).collect::<Vec<_>>();
    let mut nested_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<CpuColorFrame>>>();
    let mut title_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<ResolvedExportTitle>>>();
    let mut transition_inputs = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<(ResolvedExportTransitionInput, ResolvedExportTransitionInput)>>>();

    for (index, element) in render_plan.elements.iter().enumerate() {
        match element {
            TimelineRenderPlanElement::Media(media) => {
                if !temporal_layers.contains_key(&media.placement) {
                    decoded_media[index] = Some(decode_export_media_plan(
                        media_dependencies,
                        media,
                        export_cpu_media_limit(node, index, decode_limit),
                        &color_context,
                        &mut decode_cache,
                        context.input_color_counts.as_deref_mut(),
                        context.stage_diagnostics.as_deref_mut(),
                        context.visual_session,
                        context.cancellation,
                        ExportDecodedSourceRoute::CpuWorking,
                    )?);
                }
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                title_media[index] = Some(
                    if let Some(temporal) = temporal_layers.get(&title.placement) {
                        ResolvedExportTitle {
                            frame: temporal.frame.clone(),
                            source_geometry: None,
                            transform: project_export_picture_affine(
                                title.transform,
                                temporal.source_to_display_affine,
                                temporal.source_resolution,
                                decoded_frame_resolution(&temporal.frame),
                                author_resolution,
                                resolution,
                                "temporal title",
                            )?,
                        }
                    } else {
                        render_export_basic_title_plan(
                            context.visual_session,
                            materialization,
                            title,
                            width,
                            height,
                            color_context.working_color_space(),
                        )?
                    },
                );
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                let left = resolve_export_transition_input(
                    context,
                    inputs,
                    materialization,
                    &transition.left,
                    resolution,
                    &color_context,
                    &mut decode_cache,
                    &temporal_layers,
                )?;
                let right = resolve_export_transition_input(
                    context,
                    inputs,
                    materialization,
                    &transition.right,
                    resolution,
                    &color_context,
                    &mut decode_cache,
                    &temporal_layers,
                )?;
                transition_inputs[index] = Some((left, right));
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::NestedSequence(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }

    for (index, element) in render_plan.elements.iter().enumerate() {
        let TimelineRenderPlanElement::NestedSequence(nested) = element else {
            continue;
        };
        if !temporal_layers.contains_key(&nested.placement) {
            nested_media[index] = Some(
                prepared_export_nested_output(
                    inputs,
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?
                .clone(),
            );
        }
    }

    let mut heterogeneous_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<CpuColorFrame>>>();
    for route in heterogeneous {
        let element = render_plan.elements.get(route.element_index).ok_or_else(|| {
            format!(
                "heterogeneous route references missing render-plan element {}",
                route.element_index
            )
        })?;
        let input = match element {
            TimelineRenderPlanElement::Media(media) => {
                if let Some(temporal) = temporal_layers.get(&media.placement) {
                    HeterogeneousCpuPrefixSource::working_frame(temporal.frame.clone())
                } else {
                    HeterogeneousCpuPrefixSource::working_frame(
                        decoded_media[route.element_index]
                            .as_ref()
                            .ok_or_else(|| {
                                "heterogeneous media plan was not resolved before Effect execution"
                                    .to_owned()
                            })?
                            .cpu_frame()?
                            .clone(),
                    )
                }
            }
            TimelineRenderPlanElement::BasicTitle(_) => {
                HeterogeneousCpuPrefixSource::working_frame(
                    title_media[route.element_index]
                        .as_ref()
                        .ok_or_else(|| {
                            "heterogeneous Basic Title was not resolved before Effect execution"
                                .to_owned()
                        })?
                        .frame
                        .clone(),
                )
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                if let Some(temporal) = temporal_layers.get(&nested.placement) {
                    HeterogeneousCpuPrefixSource::working_frame(temporal.frame.clone())
                } else {
                    HeterogeneousCpuPrefixSource::working_frame(
                        nested_media[route.element_index].as_ref().ok_or_else(|| {
                            "heterogeneous nested Sequence was not resolved before Effect execution"
                                .to_owned()
                        })?.clone(),
                    )
                }
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                HeterogeneousCpuPrefixSource::solid_color(
                    route.route.frame_extent(),
                    materialization
                        .image_sampling(Resolution {
                            width: route.route.frame_extent().width(),
                            height: route.route.frame_extent().height(),
                        })
                        .map_err(|error| error.to_string())?,
                    solid.color,
                )
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::CrossDissolve(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {
                return Err(format!(
                    "unsupported heterogeneous route escaped preflight at {}",
                    route.placement.label()
                ));
            }
        };
        let cpu = context.visual_session.composite_scratch.cpu_visual_execution_lease();
        let mut sources = ExportProcessorSources::new(
            node.evaluation().execution_request(),
            &cpu,
            context.media,
            &color_context,
            &decode_cache,
            context.input_color_counts.as_deref_mut(),
            context.stage_diagnostics.as_deref_mut(),
        );
        let output = context
            .visual_session
            .execute_heterogeneous_element_with_sources(
                route,
                input,
                color_context.working_color_space(),
                context.cancellation,
                Some(&mut sources),
            )
            .map_err(|error| error.to_string())?;
        let slot = heterogeneous_media.get_mut(route.element_index).ok_or_else(|| {
            format!(
                "heterogeneous output references missing render-plan element {}",
                route.element_index
            )
        })?;
        *slot = Some(output);
    }

    let mut composite_elements = Vec::with_capacity(render_plan.len());
    for (index, element) in render_plan.elements.iter().enumerate() {
        match element {
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                composite_elements.push(TimelineCompositeElement::Adjustment(
                    TimelineAdjustmentLayer {
                        processor_input_plan: processor_sources::clip_input_plan(
                            node.program(),
                            node.evaluation().execution_request(),
                            adjustment.placement,
                            &adjustment.effect_graph,
                        )?,
                        effect_graph: adjustment.effect_graph.clone(),
                        opacity: adjustment.opacity,
                        blend_policy: adjustment.blend_policy,
                        frame_seed: adjustment.frame_seed,
                    },
                ));
            }
            TimelineRenderPlanElement::TimelineGrade(grade) => {
                composite_elements.push(TimelineCompositeElement::Adjustment(
                    TimelineAdjustmentLayer {
                        processor_input_plan: None,
                        effect_graph: grade.effect_graph.clone(),
                        opacity: 1.0,
                        blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                        frame_seed: grade.frame_seed,
                    },
                ));
            }
            TimelineRenderPlanElement::Media(media) => {
                let (resolved_frame, source_resolution, source_to_display_affine) =
                    if let Some(temporal) = temporal_layers.get(&media.placement) {
                        (
                            &temporal.frame,
                            temporal.source_resolution,
                            temporal.source_to_display_affine,
                        )
                    } else {
                        let decoded = decoded_media[index].as_ref().ok_or_else(|| {
                            "media plan was not resolved before compositing".to_owned()
                        })?;
                        (
                            decoded.cpu_frame()?,
                            decoded.source_resolution,
                            decoded.picture_geometry.source_to_display_affine(),
                        )
                    };
                let frame = heterogeneous_media[index].as_ref().unwrap_or(resolved_frame);
                let transform = project_export_picture_affine(
                    media.transform,
                    source_to_display_affine,
                    source_resolution,
                    decoded_frame_resolution(frame),
                    author_resolution,
                    resolution,
                    "media",
                )?;
                composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    effect_graph: media.effect_graph.clone(),
                    frame_seed: media.frame_seed,
                    processor_input_plan: processor_sources::clip_input_plan(
                        node.program(),
                        node.evaluation().execution_request(),
                        media.placement,
                        &media.effect_graph,
                    )?,
                }));
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                let resolved = title_media[index].as_ref().ok_or_else(|| {
                    "Basic Title plan was not resolved before compositing".to_owned()
                })?;
                let frame = heterogeneous_media[index].as_ref().unwrap_or(&resolved.frame);
                composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame,
                    opacity: title.opacity,
                    blend_mode: title.blend_mode,
                    transform: resolved.transform,
                    effect_graph: title.effect_graph.clone(),
                    frame_seed: title.frame_seed,
                    processor_input_plan: processor_sources::title_input_plan(
                        node.program(),
                        node.evaluation().execution_request(),
                        title.placement,
                        &title.effect_graph,
                        resolved.source_geometry,
                    )?,
                }));
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                let (resolved_frame, source_resolution) =
                    if let Some(temporal) = temporal_layers.get(&nested.placement) {
                        (&temporal.frame, temporal.source_resolution)
                    } else {
                        let frame = nested_media[index].as_ref().ok_or_else(|| {
                            "nested-Sequence plan was not resolved before compositing".to_owned()
                        })?;
                        let child_id = export_nested_child(
                            closure,
                            node_id,
                            nested.placement,
                            PreparedVisualNestedSample::Current,
                        )?;
                        let source_resolution =
                            export_visual_node(closure, child_id)?.author_resolution();
                        (frame, source_resolution)
                    };
                let frame = heterogeneous_media[index].as_ref().unwrap_or(resolved_frame);
                let transform = project_export_affine(
                    nested.transform,
                    source_resolution,
                    decoded_frame_resolution(frame),
                    author_resolution,
                    resolution,
                    "nested Sequence",
                )?;
                composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame,
                    opacity: nested.opacity,
                    blend_mode: nested.blend_mode,
                    transform,
                    effect_graph: nested.effect_graph.clone(),
                    frame_seed: nested.frame_seed,
                    processor_input_plan: processor_sources::clip_input_plan(
                        node.program(),
                        node.evaluation().execution_request(),
                        nested.placement,
                        &nested.effect_graph,
                    )?,
                }));
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                let transform = project_export_affine(
                    solid.transform,
                    author_resolution,
                    resolution,
                    author_resolution,
                    resolution,
                    "solid color",
                )?;
                let materialized = heterogeneous_media[index]
                    .as_ref()
                    .or_else(|| temporal_layers.get(&solid.placement).map(|layer| &layer.frame));
                if let Some(frame) = materialized {
                    composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                        frame,
                        opacity: solid.opacity,
                        blend_mode: solid.blend_mode,
                        transform,
                        effect_graph: solid.effect_graph.clone(),
                        frame_seed: solid.frame_seed,

                        processor_input_plan: processor_sources::clip_input_plan(
                            node.program(),
                            node.evaluation().execution_request(),
                            solid.placement,
                            &solid.effect_graph,
                        )?,
                    }));
                } else {
                    composite_elements.push(TimelineCompositeElement::SolidColor(
                        TimelineSolidColorLayer {
                            color: solid.color,
                            opacity: solid.opacity,
                            blend_mode: solid.blend_mode,
                            transform,
                            effect_graph: solid.effect_graph.clone(),
                            frame_seed: solid.frame_seed,

                            processor_input_plan: processor_sources::clip_input_plan(
                                node.program(),
                                node.evaluation().execution_request(),
                                solid.placement,
                                &solid.effect_graph,
                            )?,
                        },
                    ));
                }
            }
            TimelineRenderPlanElement::RegisteredTransition(plan) => {
                composite_elements.push(TimelineCompositeElement::RegisteredTransition(
                    plan.composite_layer(plan.output_alpha()),
                ));
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                let Some((left, right)) = transition_inputs[index].as_ref() else {
                    return Err("Cross Dissolve inputs were not resolved".to_owned());
                };
                composite_elements.push(TimelineCompositeElement::CrossDissolve(
                    TimelineCrossDissolveLayer {
                        left: lower_export_transition_input(
                            closure,
                            node_id,
                            materialization,
                            resolution,
                            &transition.left,
                            left,
                        )?,
                        right: lower_export_transition_input(
                            closure,
                            node_id,
                            materialization,
                            resolution,
                            &transition.right,
                            right,
                        )?,
                        progress: transition.progress as f32,
                    },
                ));
            }
        }
    }

    if composite_elements.is_empty() {
        finish_empty_sequence_target(
            &mut target,
            frame_contract,
            width,
            height,
            color_context.working_color_space(),
            materialization.image_sampling(resolution).map_err(|error| error.to_string())?,
            context.alpha_mode,
        );
        return Ok(());
    }

    let effect_execution_generation = context.visual_session.effect_execution_generation;
    context
        .visual_session
        .composite_scratch
        .bind_effect_execution_generation(effect_execution_generation);
    let composite_options = if matches!(
        &target,
        SequenceRenderTarget::Deliverable(_) | SequenceRenderTarget::Resident(_)
    ) && context.alpha_mode == ExportAlphaMode::FlattenBlack
    {
        TimelineCompositeOptions::opaque_black()
    } else {
        TimelineCompositeOptions::default()
    };
    let mut checkpoint = || {
        context
            .cancellation
            .is_canceled()
            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
    };
    let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
    if context.visual_session.composite_scratch.has_sequential_render()
        && let Some(scope) = node.sequential_render_scope()
    {
        control.bind_sequential_scope(scope);
    }
    let rendered = {
        let cpu = context.visual_session.composite_scratch.cpu_visual_execution_lease();
        let mut sources = ExportProcessorSources::new(
            node.evaluation().execution_request(),
            &cpu,
            context.media,
            &color_context,
            &decode_cache,
            context.input_color_counts.as_deref_mut(),
            context.stage_diagnostics.as_deref_mut(),
        );
        sources
            .retain_temporal_working_sources(&mut context.visual_session.temporal_working_sources);
        let authority = sources.authority.clone();
        let mut sources = processor_sources::ExportTimelineProcessorSources {
            sources: &mut sources,
            visual: &context.visual_session.prepared_visual,
            decode: &mut context.visual_session.decode_context,
            titles: &mut context.visual_session.title_rasterizer,
            node,
            cpu,
        };
        let mut inputs = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
            authority,
            &mut sources,
        );
        mondrian_renderer::composite_timeline_elements_color_frame_with_inputs(
            width,
            height,
            &composite_elements,
            composite_options,
            TimelineEffectColorRuntime::new(
                color_context.engine(),
                color_context.working_color_space(),
                materialization.image_sampling(resolution).map_err(|error| error.to_string())?,
            ),
            &mut context.visual_session.composite_scratch,
            &mut control,
            Some(&mut inputs),
        )
    }
    .map_err(|error| format!("timeline composite failed: {error}"))?;
    if let Some(diagnostics) = context.composite_diagnostics.as_deref_mut() {
        diagnostics.accumulate(rendered.diagnostics);
    }
    if rendered.diagnostics.uses_legacy_rgba8() {
        let breakdown = rendered.diagnostics.legacy_breakdown();
        return Err(format!(
            "final export working composite failed closed; renderer selected the legacy RGBA8 route (media_effect={}, solid_effect={}, adjustment_effect={}, other={})",
            breakdown.media_effect,
            breakdown.solid_effect,
            breakdown.adjustment_effect,
            breakdown
                .total()
                .saturating_sub(breakdown.media_effect)
                .saturating_sub(breakdown.solid_effect)
                .saturating_sub(breakdown.adjustment_effect),
        ));
    }

    // A processor can fetch history after we prepare its current input.
    // Count the composite's use of that input last, or admitting the next
    // picture can evict exactly what its processor will ask for.
    let sources = &mut context.visual_session.temporal_working_sources;
    if sources.retained.len() > 1 {
        for element in &composite_elements {
            if let TimelineCompositeElement::Media(media) = element
                && media.processor_input_plan.is_some()
            {
                sources.touch_current(media.frame);
            }
        }
    }

    let frame = if context.alpha_mode == ExportAlphaMode::FlattenBlack
        && !matches!(&target, SequenceRenderTarget::Working(_))
    {
        flatten_cpu_delivery_frame(rendered.frame, context.cancellation)?
    } else {
        rendered.frame
    };
    let output_target = match target {
        SequenceRenderTarget::Working(output) => {
            *output = Some(frame);
            return Ok(());
        }
        SequenceRenderTarget::Resident(resident) => {
            return finish_export_gpu_visual_output_resident(
                context,
                &color_context,
                ExportGpuBoundaryInput::Cpu(&frame),
                resident,
            );
        }
        SequenceRenderTarget::Deliverable(canvas) => canvas,
    };

    let mut gpu_output_fallback_reasons = ExportGpuOutputFallbackBreakdown::default();
    let mut gpu_output_attempts = 0u64;
    let mut gpu_output_cpu_fallbacks = 0u64;
    let boundary = export_delivery_output_boundary(&color_context, context.delivery_pixels)?;
    if color_context.output_tone_map()
        && boundary.ocio_display_view().is_none()
        && let Some(diagnostics) = context.export_diagnostics.as_deref_mut()
    {
        diagnostics.record_output_transform_issue(
            ExportOutputTransformIssueReason::ToneMapRequestedWithoutExportViewTransform,
        );
    }
    let output_encoding = if frame_contract.requires_float_output_boundary()
        || context.delivery_pixels.legalizer.is_active()
    {
        mondrian_renderer::ColorFrameEncoding::EncodedFloat
    } else {
        mondrian_renderer::ColorFrameEncoding::EncodedRgba8
    };
    let attempt = if context.visual_session.resource_policy.opportunistic_gpu_acceleration
        && ProgramOutputModule::gpu_accepts_input_alpha(
            frame.descriptor(),
            &boundary,
            output_encoding,
        ) {
        gpu_output_attempts = gpu_output_attempts.saturating_add(1);
        match context.visual_session.gpu_output.execute(
            &frame,
            &boundary,
            context.delivery_pixels,
            context.cancellation,
        ) {
            Ok(attempt) => Some(attempt),
            Err(ExportGpuOutputExecutionError::Canceled) => {
                return Err("export GPU output readback canceled".to_owned());
            }
            Err(ExportGpuOutputExecutionError::DeviceTimedOut) => {
                gpu_output_cpu_fallbacks = gpu_output_cpu_fallbacks.saturating_add(1);
                gpu_output_fallback_reasons = gpu_output_fallback_reasons
                    .add_reason(ExportGpuOutputFallbackReason::ReadbackTimedOut);
                None
            }
            Err(ExportGpuOutputExecutionError::Fallback(reason)) => {
                gpu_output_cpu_fallbacks = gpu_output_cpu_fallbacks.saturating_add(1);
                gpu_output_fallback_reasons = gpu_output_fallback_reasons.add_reason(reason);
                None
            }
            Err(ExportGpuOutputExecutionError::Packing(error)) => {
                return Err(format!(
                    "export GPU output cannot enter the declared FFmpeg pipe: {error}"
                ));
            }
        }
    } else {
        None
    };

    let final_bytes = match attempt {
        Some(attempt) => {
            if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
                diagnostics.accumulate(attempt.stage_diagnostics);
            }
            attempt.pipe_bytes
        }
        None => {
            if frame_contract.requires_float_output_boundary()
                || context.delivery_pixels.legalizer.is_active()
            {
                match cpu_output_boundary_float(
                    &frame,
                    &boundary,
                    context.visual_session.composite_scratch.color_execution_mut(),
                ) {
                    Ok(float_result) => {
                        if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
                            diagnostics.accumulate(float_result.stage_diagnostics);
                        }
                        let alpha = float_result.frame.descriptor().alpha;
                        let mut encoded = float_result.frame.into_rgba_f32();
                        if context.delivery_pixels.legalizer.is_active() {
                            let compliance = SignalComplianceContract::normalized_rgb(
                                boundary.output_color_space(),
                            )
                            .map_err(|error| {
                                format!("export legalizer contract failed: {error}")
                            })?;
                            legalize_encoded_rgba_f32(
                                &mut encoded.data,
                                compliance,
                                context.delivery_pixels.legalizer,
                            )
                            .map_err(|error| format!("export legalizer failed: {error}"))?;
                        }
                        let flat: &[f32] = bytemuck::cast_slice(&encoded.data);
                        context.delivery_pixels
                            .pack_float(flat, alpha)
                            .map_err(|error| format!("export CPU float output cannot enter the declared FFmpeg pipe: {error}"))?
                    }
                    Err(float_err) => {
                        if let Some(diagnostics) = context.export_diagnostics.as_deref_mut() {
                            diagnostics.record_export_output_boundary(
                                gpu_output_attempts,
                                gpu_output_cpu_fallbacks,
                                gpu_output_fallback_reasons,
                            );
                            diagnostics.record_output_precision_failure(
                                ExportOutputPrecisionFailureReason::FloatBoundaryUnavailable,
                            );
                        }
                        return Err(format!(
                            "high-precision export output boundary failed closed; refusing RGBA8 downgrade: {float_err}"
                        ));
                    }
                }
            } else {
                let encoded = ProgramOutputModule::execute_cpu_rgba8(
                    &frame,
                    &boundary,
                    context.visual_session.composite_scratch.color_execution_mut(),
                )
                .map_err(|err| format!("final color transform failed: {err}"))?;
                if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
                    diagnostics.accumulate(encoded.stage_diagnostics);
                }
                frame_contract.pack_rgba8(&encoded.rgba).map_err(|error| {
                    format!("export RGBA8 output cannot enter the declared FFmpeg pipe: {error}")
                })?
            }
        }
    };

    if let Some(diagnostics) = context.export_diagnostics.as_deref_mut() {
        diagnostics.record_export_output_boundary(
            gpu_output_attempts,
            gpu_output_cpu_fallbacks,
            gpu_output_fallback_reasons,
        );
    }
    *output_target = final_bytes;
    Ok(())
}

fn export_cpu_media_limit(
    node: &PreparedVisualFrameNode<Vec<PreparedExportHeterogeneousElement>>,
    element_index: usize,
    decode_limit: Option<Resolution>,
) -> Option<Resolution> {
    // A prepared heterogeneous route still owns its sealed source extent.
    if node
        .evaluation()
        .payload()
        .iter()
        .any(|route| route.element_index == element_index)
    {
        Some(node.execution_resolution())
    } else {
        decode_limit
    }
}

fn decode_export_media_plan(
    media_dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    media: &TimelineMediaPlan,
    decode_limit: Option<Resolution>,
    color_context: &ProgramColorContext,
    cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&mut RenderColorStageDiagnostics>,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
    route: ExportDecodedSourceRoute,
) -> Result<Arc<DecodedVideoLayer>, String> {
    let (key, request) = prepare_export_media_decode(
        media_dependencies,
        media,
        decode_limit,
        color_context,
        input_color_counts,
        route,
    )?;
    if let Some(decoded) = cache.get(&key) {
        if decoded.route() != route {
            return Err("Export decode cache route disagrees with its visual owner".to_owned());
        }
        if decoded.source_fingerprint != key.source_fingerprint
            || decoded.video_stream_index != key.video_stream_index
        {
            return Err(format!(
                "asset={} export decode cache evidence diverged from admitted source revision",
                media.asset_id
            ));
        }
        return Ok(Arc::clone(decoded));
    }
    let native_import_support = if route == ExportDecodedSourceRoute::GpuInput {
        visual_session
            .gpu_output
            .native_import_support(&mut visual_session.decode_context)?
    } else {
        None
    };
    // Let a later processor request reuse this picture if Media selects the
    // same allocation again. Jobs without processor sources use no retention.
    let temporal_working_sources = (route == ExportDecodedSourceRoute::CpuWorking
        && visual_session.temporal_working_sources.max_bytes > 0
        && media.effect_graph.requires_processor_input_service())
    .then_some(&mut visual_session.temporal_working_sources);
    let original_extent = request.source_resolution;
    let decoded = decode_video_layer_scaled(
        request,
        ExportVideoLayerDecodeExecutionContext {
            native_import_support: native_import_support.as_ref(),
            color_session: visual_session.composite_scratch.color_execution_mut(),
            decode_context: &mut visual_session.decode_context,
            cancellation,
            route,
            temporal_working_sources,
        },
    )?;
    if decode_limit.is_none() && decoded.extent() != original_extent {
        return Err(format!(
            "asset={} ordered Export decoded {:?}, expected the frozen source grid {:?}",
            media.asset_id,
            decoded.extent(),
            original_extent
        ));
    }
    if decoded.source_fingerprint != key.source_fingerprint
        || decoded.video_stream_index != key.video_stream_index
    {
        return Err(format!(
            "asset={} export decode result did not prove the cache-authorizing source revision",
            media.asset_id
        ));
    }
    if let Some(diagnostics) = stage_diagnostics {
        diagnostics.accumulate(decoded.stage_diagnostics);
    }
    cache.insert(key, Arc::clone(&decoded));
    Ok(decoded)
}

fn export_temporal_media_image_domain(
    media_dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    media: &TimelineMediaPlan,
    resolution: Resolution,
    color_context: &ProgramColorContext,
) -> Result<
    (EffectFrameExtent, mondrian_core::ImageSampling),
    mondrian_renderer::TimelineTemporalPreparationError,
> {
    let invalid =
        |reason: String| mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
            clip_id: media.placement.clip_id,
            reason,
        };
    let (_, request) = prepare_export_media_decode(
        media_dependencies,
        media,
        Some(resolution),
        color_context,
        None,
        ExportDecodedSourceRoute::CpuWorking,
    )
    .map_err(invalid)?;
    let (width, height) = mondrian_media::preview::fit_target_size(
        request.source_resolution.width,
        request.source_resolution.height,
        Some(request.decode_resolution.width),
        Some(request.decode_resolution.height),
    );
    let sampling = request
        .picture_geometry
        .image_sampling(Resolution { width, height })
        .map_err(|error| invalid(error.to_string()))?;
    Ok((EffectFrameExtent::new(width, height), sampling))
}

/// Freeze a source request without borrowing the active compositor Session.
/// Both planned materialization and late processor input use this same lowering.
#[allow(clippy::too_many_arguments)]
fn prepare_export_media_decode<'a>(
    media_dependencies: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
    media: &TimelineMediaPlan,
    decode_limit: Option<Resolution>,
    color_context: &ProgramColorContext,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    route: ExportDecodedSourceRoute,
) -> Result<(ExportDecodeCacheKey, ExportVideoLayerDecodeRequest<'a>), String> {
    let unit = media.effect_graph.image_scale_requirement()
        == mondrian_effects::EffectImageScaleRequirement::Unit;
    if unit && route != ExportDecodedSourceRoute::CpuWorking {
        return Err("Unit-scale media Effects require the complete CPU source route".to_owned());
    }
    let dependency = media_dependencies
        .get(&media.asset_id)
        .ok_or_else(|| format!("导出快照缺少素材依赖: {}", media.asset_id))?;
    let input_video_range = resolve_export_input_video_range(
        media_dependencies,
        media.asset_id,
        dependency.interpretation,
    );
    let source_preparation = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route,
            asset_id: media.asset_id,
            color_space_override: media.color_space_override,
            auto_tone_map: media.auto_tone_map,
            dependency,
            input_video_range,
            color_context,
        },
        input_color_counts,
    )?;
    let ExportSourcePreparation { source_contract, preparation_intent, .. } = source_preparation;
    let source_resolution = dependency.source_resolution.ok_or_else(|| {
        format!(
            "asset={} export snapshot has no source extent",
            media.asset_id
        )
    })?;
    let picture_metadata = dependency.picture.ok_or_else(|| {
        format!(
            "asset={} export snapshot has no source picture interpretation",
            media.asset_id
        )
    })?;
    let picture_geometry = ResolvedPictureGeometry::resolve(
        source_resolution,
        picture_metadata,
        media.pixel_aspect_ratio_override,
        media.field_order_override,
    )
    .map_err(|error| {
        format!(
            "asset={} export picture interpretation is unsupported: {error}",
            media.asset_id
        )
    })?;
    let decode_resolution = if unit {
        source_resolution
    } else {
        decode_limit.unwrap_or(source_resolution)
    };
    let key = ExportDecodeCacheKey::new(
        media.asset_id,
        dependency,
        media.source_sample,
        source_contract,
        preparation_intent.clone(),
        media.alpha_interpretation,
        decode_resolution,
        source_resolution,
        picture_geometry,
    )?;
    Ok((
        key,
        ExportVideoLayerDecodeRequest {
            asset_id: media.asset_id,
            dependency,
            source_sample: media.source_sample,
            decode_resolution,
            source_resolution,
            picture_geometry,
            source_color: source_contract,
            alpha_interpretation: media.alpha_interpretation,
            preparation_intent,
        },
    ))
}

/// Exact decode and renderer-preparation contract selected for one export source.
///
/// Keeping resolution behind this narrow Interface gives Preview-independent
/// Export callers one closed decision for color-managed, DataTexture, and
/// rejected inputs. Decode and cache code consume the result without
/// reinterpreting authored or probe evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportSourcePreparation {
    source_contract: PreviewSourceColorContract,
    preparation_intent: SourceFramePreparationIntent,
    resolution_source: InputColorResolutionSource,
}

struct ExportSourcePreparationRequest<'a> {
    asset_id: AssetId,
    color_space_override: Option<ColorSpace>,
    auto_tone_map: bool,
    dependency: &'a crate::preset::ExportMediaDependency,
    input_video_range: DecodedVideoRangeContract,
    color_context: &'a ProgramColorContext,
    route: ExportDecodedSourceRoute,
}

fn resolve_export_source_preparation(
    request: ExportSourcePreparationRequest<'_>,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
) -> Result<ExportSourcePreparation, String> {
    let ExportSourcePreparationRequest {
        asset_id,
        color_space_override,
        auto_tone_map,
        dependency,
        input_video_range,
        color_context,
        route,
    } = request;
    let input_color_resolution =
        color_context.missing_metadata_policy().resolve_asset_input_decision(
            color_space_override,
            dependency.interpretation,
            dependency
                .color_diagnostic
                .as_ref()
                .and_then(mondrian_media::VideoColorDiagnostic::executable_color_space)
                .or_else(|| {
                    dependency
                        .source_video_stream
                        .as_ref()
                        .and_then(mondrian_media::VideoStreamInfo::executable_color_space)
                }),
            color_context.working_color_space(),
        );
    if let Some(counts) = input_color_counts {
        counts.record(input_color_resolution.source);
    }
    let (source_contract, preparation_intent) = match input_color_resolution.resolved {
        ResolvedInputColor::Color(color_space) => (
            SourceColorModule::decode_contract(
                color_space,
                input_video_range,
                input_color_resolution.source,
            ),
            SourceFramePreparationIntent::ColorManaged(match route {
                ExportDecodedSourceRoute::CpuWorking => {
                    SourceColorModule::cpu_intent(&color_context.media_input(auto_tone_map))
                }
                ExportDecodedSourceRoute::GpuInput => {
                    SourceColorModule::gpu_intent(&color_context.media_input(auto_tone_map))
                }
            }),
        ),
        ResolvedInputColor::Data => {
            let sampling = dependency
                .color_diagnostic
                .as_ref()
                .and_then(|diagnostic| diagnostic.sampling)
                .ok_or_else(|| {
                    format!(
                        "asset={} path={} data-texture export requires proven source sampling",
                        asset_id,
                        dependency.path.display()
                    )
                })?;
            if !sampling.pixel_format.is_rgb() {
                return Err(format!(
                    "asset={} path={} data-texture export requires RGB source sampling, got {:?}",
                    asset_id,
                    dependency.path.display(),
                    sampling.pixel_format
                ));
            }
            (
                PreviewSourceColorContract::data_texture(input_video_range),
                SourceFramePreparationIntent::data_texture(color_context.working_color_space()),
            )
        }
        ResolvedInputColor::Rejected => {
            let diagnostic = dependency
                .color_diagnostic
                .as_ref()
                .map(mondrian_media::VideoColorDiagnostic::summary)
                .unwrap_or_else(|| "unavailable".to_string());
            return Err(format!(
                "asset={} path={} missing color metadata rejected by sequence policy {:?}; resolution={:?} override={:?} detected={:?} working={:?}; {}",
                asset_id,
                dependency.path.display(),
                color_context.missing_metadata_policy(),
                input_color_resolution.source,
                input_color_resolution.override_color_space,
                input_color_resolution.executable_color_space,
                input_color_resolution.working_color_space,
                diagnostic
            ));
        }
    };
    let source_contract = dependency
        .source_video_stream
        .as_ref()
        .map_or(source_contract, |stream| {
            source_contract.with_video_stream_sampling(stream)
        })
        .with_matrix_interpretation(dependency.interpretation.matrix);
    Ok(ExportSourcePreparation {
        source_contract,
        preparation_intent,
        resolution_source: input_color_resolution.source,
    })
}

fn render_export_basic_title_plan(
    visual_session: &mut ExportVisualRenderSession,
    materialization: PreparedVisualMaterializationContract,
    title: &TimelineBasicTitlePlan,
    width: u32,
    height: u32,
    working_color_space: WorkingColorSpace,
) -> Result<ResolvedExportTitle, String> {
    let target_resolution = mondrian_core::Resolution { width, height };
    let author_resolution = materialization.author_resolution();
    let raster = visual_session
        .title_rasterizer
        .rasterize(
            &title.title,
            author_resolution,
            materialization.title_safe_margin(),
            target_resolution,
            working_color_space,
            materialization.sample_aspect_ratio(),
        )
        .map_err(|error| format!("Basic Title generation failed closed: {error}"))?;
    let transform = project_basic_title_transform(
        title.transform,
        raster.sampled_source_to_author(),
        author_resolution,
        target_resolution,
    )
    .ok_or_else(|| "Basic Title export transform geometry is invalid".to_owned())?;
    let source_geometry = Some(raster.metadata());
    Ok(ResolvedExportTitle {
        frame: raster.into_frame(),
        transform,
        source_geometry,
    })
}

fn resolve_export_temporal_batches(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    batches: &[TimelineTemporalDemandBatch],
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<HashMap<TimelineClipExecutionRef, PreparedExportTemporalLayer>, String> {
    use mondrian_effects::EffectProcessorControl;

    let node = inputs.node();
    let materialization = node.materialization_contract();
    let color_context = node.color_context().clone();
    let resolution = node.execution_resolution();
    let mut layers = HashMap::with_capacity(batches.len());
    for batch in batches {
        if context.cancellation.is_canceled() {
            return Err("export temporal dependency preparation was canceled".to_owned());
        }
        let mut source_resolution = None;
        let mut source_to_display_affine = None;
        let mut resolved = Vec::with_capacity(batch.source_demands().len());
        for demand in batch.source_demands() {
            let (frame, current_source_resolution, current_source_to_display_affine) =
                resolve_export_temporal_source(
                    context,
                    inputs,
                    materialization,
                    &color_context,
                    resolution,
                    batch,
                    demand,
                    decode_cache,
                )?;
            if source_resolution
                .replace(current_source_resolution)
                .is_some_and(|previous| previous != current_source_resolution)
            {
                return Err(format!(
                    "Clip {} temporal requests resolved with inconsistent authoring extents",
                    batch.placement().clip_id
                ));
            }
            if source_to_display_affine
                .replace(current_source_to_display_affine)
                .is_some_and(|previous| previous != current_source_to_display_affine)
            {
                return Err(format!(
                    "Clip {} temporal requests resolved with inconsistent picture geometry",
                    batch.placement().clip_id
                ));
            }
            resolved.push((
                demand.effect_request,
                export_temporal_tile(&frame, demand.effect_request, context.cancellation)?,
            ));
        }
        let source_identity =
            export_temporal_source_identity(context, inputs, batch, &color_context)?;
        let mut prepared = PreparedTemporalFrameSet::prepare(
            source_identity,
            batch.effect_demands().clone(),
            resolved,
        )
        .map_err(|error| format!("export temporal frame set is invalid: {error}"))?;
        let owner = node.evaluation().execution_request();
        let plan = processor_sources::clip_input_plan(
            node.program(),
            owner,
            batch.placement(),
            batch.graph(),
        )?
        .map(|plan| {
            if let Some(domain) = batch.title_image_domain() {
                plan.as_ref()
                    .clone()
                    .with_title_image_domain(domain)
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            } else {
                Ok(plan)
            }
        })
        .transpose()?;
        let mut checkpoint = || {
            context
                .cancellation
                .is_canceled()
                .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        control.bind_observation(context.visual_session.composite_scratch.processor_observation());
        let session = &mut context.visual_session;
        let cpu = session.composite_scratch.cpu_visual_execution_lease();
        let scratch = &mut session.composite_scratch;
        let mut run = |control: &mut EffectProcessorControl<'_>| {
            scratch.execute_prepared_temporal_batch_with_control(batch, &mut prepared, control)
        };
        let output = if let Some(plan) = plan {
            let mut sources = ExportProcessorSources::new(
                owner,
                &cpu,
                context.media,
                &color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
            );
            sources.retain_temporal_working_sources(&mut session.temporal_working_sources);
            let authority = sources.authority.clone();
            let mut sources = processor_sources::ExportTimelineProcessorSources {
                sources: &mut sources,
                visual: &session.prepared_visual,
                decode: &mut session.decode_context,
                titles: &mut session.title_rasterizer,
                node,
                cpu,
            };
            let mut inputs = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
                authority,
                &mut sources,
            );
            inputs
                .with_clip_inputs(
                    &plan,
                    None,
                    color_context.working_color_space(),
                    &mut control,
                    run,
                )
                .map_err(|error| format!("export temporal input service failed: {error}"))?
        } else {
            run(&mut control)
        }
        .map_err(|error| format!("export temporal Effect execution failed: {error}"))?;
        let tile = output.tile();
        if tile.roi() != tile.frame_extent().full_frame_roi() {
            return Err(
                "export temporal execution did not produce the required full-frame result"
                    .to_owned(),
            );
        }
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            sampling: tile.sampling(),
            width: tile.frame_extent().width(),
            height: tile.frame_extent().height(),
            data: tile.pixels().to_vec(),
            color_space: color_context.working_color_space(),
        });
        let layer = PreparedExportTemporalLayer {
            frame,
            source_resolution: source_resolution.unwrap_or(resolution),
            source_to_display_affine: source_to_display_affine
                .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        };
        if layers.insert(batch.placement(), layer).is_some() {
            return Err(format!(
                "Clip {} produced more than one temporal execution batch",
                batch.placement().clip_id
            ));
        }
    }
    Ok(layers)
}

#[allow(clippy::too_many_arguments)]
fn resolve_export_temporal_source(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    color_context: &ProgramColorContext,
    resolution: Resolution,
    batch: &TimelineTemporalDemandBatch,
    demand: &mondrian_renderer::TimelineTemporalSourceDemand,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<(CpuColorFrame, Resolution, [f32; 6]), String> {
    if context.cancellation.is_canceled() {
        return Err("export temporal source resolution was canceled".to_owned());
    }
    let (frame, source_resolution, source_to_display_affine) = match &demand.source {
        TimelineTemporalSource::BasicTitle { title } => {
            let domain =
                batch.title_image_domain().ok_or("temporal title lost its bound image domain")?;
            let session = &mut *context.visual_session;
            let scratch = &session.composite_scratch;
            let mut checkpoint = || {
                context
                    .cancellation
                    .is_canceled()
                    .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
            };
            let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
            let coverage = batch.effect_demands().coverage_bytes();
            let frame = processor_sources::materialize_title_sample(
                &mut session.title_rasterizer,
                materialization,
                domain,
                title,
                color_context.working_color_space(),
                &mut |bytes| {
                    let bytes = bytes.checked_add(coverage).ok_or(
                        mondrian_effects::EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                    )?;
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
            .map_err(|error| error.to_string())?;
            let extent = domain.image().extent();
            (
                frame,
                Resolution { width: extent.width(), height: extent.height() },
                domain.image().sampled_source_to_author(),
            )
        }
        TimelineTemporalSource::Media {
            asset_id,
            source_sample,
            color_space_override,
            picture_overrides,
            alpha_interpretation,
            auto_tone_map,
        } => {
            let plan = TimelineMediaPlan {
                placement: demand.placement,
                asset_id: *asset_id,
                color_space_override: *color_space_override,
                pixel_aspect_ratio_override: picture_overrides.pixel_aspect_ratio,
                field_order_override: picture_overrides.field_order,
                alpha_interpretation: *alpha_interpretation,
                frame_rate_override: None,
                source_sample: *source_sample,
                opacity: 1.0,
                blend_mode: mondrian_core::BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_graph: Arc::clone(batch.graph()),
                frame_seed: demand.effect_request.time().numerator(),
                auto_tone_map: *auto_tone_map,
            };
            let decoded = decode_export_media_plan(
                context.media,
                &plan,
                Some(resolution),
                color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                ExportDecodedSourceRoute::CpuWorking,
            )?;
            (
                decoded.cpu_frame()?.clone(),
                decoded.source_resolution,
                decoded.picture_geometry.source_to_display_affine(),
            )
        }
        TimelineTemporalSource::NestedSequence { sequence_id, .. } => {
            let child_id = export_nested_child(
                inputs.closure(),
                inputs.node().id(),
                demand.placement,
                PreparedVisualNestedSample::Temporal(demand.effect_request),
            )?;
            let child_node = export_visual_node(inputs.closure(), child_id)?;
            if child_node.sequence_id() != *sequence_id {
                return Err(format!(
                    "prepared temporal binding for Clip {} resolved Sequence {}, expected {sequence_id}",
                    demand.placement.clip_id,
                    child_node.sequence_id()
                ));
            }
            let child_resolution = child_node.execution_resolution();
            let child_author_resolution = child_node.author_resolution();
            let extent = demand.effect_request.frame_extent();
            let expected = Resolution { width: extent.width(), height: extent.height() };
            if child_resolution != expected {
                return Err(format!(
                    "nested Sequence {sequence_id} temporal source extent {:?} differs from admitted Effect extent {:?}; resampling before Effects is not permitted",
                    child_resolution, expected
                ));
            }
            (
                prepared_export_nested_output(
                    inputs,
                    demand.placement,
                    PreparedVisualNestedSample::Temporal(demand.effect_request),
                )?
                .clone(),
                child_author_resolution,
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            )
        }
        TimelineTemporalSource::SolidColor { color } => {
            let extent = demand.effect_request.frame_extent();
            let pixel = [color.r, color.g, color.b, color.a];
            (
                CpuColorFrame::working(WorkingRgbaF32Frame {
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    sampling: materialization
                        .image_sampling(Resolution {
                            width: extent.width(),
                            height: extent.height(),
                        })
                        .map_err(|error| error.to_string())?,
                    width: extent.width(),
                    height: extent.height(),
                    data: vec![pixel; extent.width() as usize * extent.height() as usize],
                    color_space: color_context.working_color_space(),
                }),
                materialization.author_resolution(),
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            )
        }
    };
    let descriptor = frame.descriptor();
    let expected = demand.effect_request.frame_extent();
    if descriptor.width != expected.width() || descriptor.height != expected.height() {
        return Err(format!(
            "Clip {} temporal source resolved to {}x{}, expected {}x{}",
            batch.placement().clip_id,
            descriptor.width,
            descriptor.height,
            expected.width(),
            expected.height()
        ));
    }
    if descriptor.color_space.working() != Some(color_context.working_color_space()) {
        return Err(format!(
            "Clip {} temporal source did not resolve to parent working-space image contract",
            batch.placement().clip_id
        ));
    }
    Ok((frame, source_resolution, source_to_display_affine))
}

fn export_temporal_tile(
    frame: &CpuColorFrame,
    request: mondrian_effects::EffectTemporalFrameRequest,
    cancellation: &ExecutionCancellationToken,
) -> Result<EffectFrameTileF32, String> {
    EffectFrameTileF32::from_working_frame(
        frame.rgba_f32(),
        request,
        request.time().numerator(),
        &mut || {
            if cancellation.is_canceled() {
                return Err(mondrian_effects::EffectTemporalFrameProviderError::Canceled);
            }
            Ok(())
        },
    )
    .map_err(|error| error.to_string())
}

fn export_temporal_source_identity(
    context: &ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    batch: &TimelineTemporalDemandBatch,
    color_context: &ProgramColorContext,
) -> Result<EffectTemporalSourceIdentity, String> {
    let closure = inputs.closure();
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.export-temporal-source.v2");
    hasher.update(batch.graph().semantic_fingerprint());
    hasher.update(batch.placement().sequence_id.0.as_bytes());
    hasher.update(batch.placement().sequence_revision.get().to_le_bytes());
    hasher.update(batch.placement().clip_id.0.as_bytes());
    hasher.update(batch.placement().clip_time.numerator().to_le_bytes());
    hasher.update(batch.placement().clip_time.denominator().to_le_bytes());
    match batch.placement().endpoint {
        mondrian_core::timeline_data::TimelineClipEndpointContext::Ordinary => {
            hasher.update([0]);
        }
        mondrian_core::timeline_data::TimelineClipEndpointContext::TransitionLeft {
            transition_id,
        } => {
            hasher.update([1]);
            hasher.update(transition_id.0.as_bytes());
        }
        mondrian_core::timeline_data::TimelineClipEndpointContext::TransitionRight {
            transition_id,
        } => {
            hasher.update([2]);
            hasher.update(transition_id.0.as_bytes());
        }
    }
    hasher.update(batch.execution_request().output_frame_seed().to_le_bytes());
    hasher.update(
        serde_json::to_vec(&color_context.working_color_space())
            .map_err(|error| error.to_string())?,
    );
    hasher
        .update(serde_json::to_vec(context.color_environment).map_err(|error| error.to_string())?);

    let mut programs = closure
        .nodes()
        .iter()
        .map(|node| {
            (
                node.sequence_id(),
                node.sequence_revision(),
                node.program().visual_author_fingerprint(),
                node.program().effect_registry_revision(),
            )
        })
        .collect::<Vec<_>>();
    programs.sort_by_key(|(sequence_id, revision, fingerprint, registry_revision)| {
        (
            sequence_id.to_string(),
            revision.get(),
            *fingerprint,
            *registry_revision,
        )
    });
    programs.dedup();
    for (sequence_id, revision, fingerprint, registry_revision) in programs {
        hasher.update(sequence_id.0.as_bytes());
        hasher.update(revision.get().to_le_bytes());
        hasher.update(fingerprint);
        hasher.update(registry_revision.to_le_bytes());
    }
    let mut media = context.media.iter().collect::<Vec<_>>();
    media.sort_by_key(|(asset_id, _)| asset_id.to_string());
    for (asset_id, dependency) in media {
        hasher.update(asset_id.0.as_bytes());
        hasher.update(serde_json::to_vec(dependency).map_err(|error| error.to_string())?);
    }
    for demand in batch.source_demands() {
        hasher.update(demand.effect_request.time().numerator().to_le_bytes());
        hasher.update(demand.effect_request.time().denominator().to_le_bytes());
        match &demand.source {
            TimelineTemporalSource::BasicTitle { title } => {
                let domain = batch
                    .title_image_domain()
                    .ok_or("temporal title identity lost its bound source domain")?;
                let materialization = inputs.node().materialization_contract();
                let request = mondrian_renderer::basic_title_raster_request_identity(
                    title,
                    materialization.author_resolution(),
                    materialization.title_safe_margin(),
                    domain.producer_resolution(),
                    inputs.node().color_context().working_color_space(),
                    materialization.sample_aspect_ratio(),
                );
                hasher.update([3]);
                hasher.update(request.digest());
                hasher.update(domain.font_fingerprint());
                for value in domain.image().origin() {
                    hasher.update(value.to_le_bytes());
                }
            }
            TimelineTemporalSource::Media {
                asset_id,
                source_sample,
                color_space_override,
                picture_overrides,
                alpha_interpretation,
                auto_tone_map,
            } => {
                hasher.update([0]);
                hasher.update(asset_id.0.as_bytes());
                hasher.update(source_sample.time().numerator().to_le_bytes());
                hasher.update(source_sample.time().denominator().to_le_bytes());
                hasher.update([match source_sample.boundary() {
                    mondrian_core::SourceSamplingBoundary::Covering => 0,
                    mondrian_core::SourceSamplingBoundary::StrictPredecessor => 1,
                }]);
                hasher.update(
                    serde_json::to_vec(color_space_override).map_err(|error| error.to_string())?,
                );
                hasher.update(
                    serde_json::to_vec(picture_overrides).map_err(|error| error.to_string())?,
                );
                hasher.update(
                    serde_json::to_vec(alpha_interpretation).map_err(|error| error.to_string())?,
                );
                hasher.update([u8::from(*auto_tone_map)]);
            }
            TimelineTemporalSource::NestedSequence {
                sequence_id,
                source_sample,
                color_processing,
            } => {
                hasher.update([1]);
                hasher.update(sequence_id.0.as_bytes());
                hasher.update(source_sample.time().numerator().to_le_bytes());
                hasher.update(source_sample.time().denominator().to_le_bytes());
                hasher.update([match source_sample.boundary() {
                    mondrian_core::SourceSamplingBoundary::Covering => 0,
                    mondrian_core::SourceSamplingBoundary::StrictPredecessor => 1,
                }]);
                hasher.update(
                    serde_json::to_vec(color_processing).map_err(|error| error.to_string())?,
                );
            }
            TimelineTemporalSource::SolidColor { color } => {
                hasher.update([2]);
                for component in [color.r, color.g, color.b, color.a] {
                    hasher.update(component.to_bits().to_le_bytes());
                }
            }
        }
    }
    Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(hasher.finalize().into()))
}

fn resolve_export_transition_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    input: &TimelineTransitionInputPlan,
    resolution: Resolution,
    color_context: &ProgramColorContext,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    temporal_layers: &HashMap<TimelineClipExecutionRef, PreparedExportTemporalLayer>,
) -> Result<ResolvedExportTransitionInput, String> {
    let Resolution { width, height } = resolution;
    if let Some(placement) = transition_input_placement(input)
        && let Some(temporal) = temporal_layers.get(&placement)
    {
        return Ok(ResolvedExportTransitionInput::Temporal(temporal.clone()));
    }
    Ok(match input {
        TimelineTransitionInputPlan::Transparent => ResolvedExportTransitionInput::Transparent,
        TimelineTransitionInputPlan::SolidColor(_) => ResolvedExportTransitionInput::SolidColor,
        TimelineTransitionInputPlan::BasicTitle(title) => {
            ResolvedExportTransitionInput::BasicTitle(render_export_basic_title_plan(
                context.visual_session,
                materialization,
                title,
                width,
                height,
                color_context.working_color_space(),
            )?)
        }
        TimelineTransitionInputPlan::Media(media) => {
            ResolvedExportTransitionInput::Decoded(decode_export_media_plan(
                context.media,
                media,
                context.visual_session.cpu_media_decode_limit(resolution),
                color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                ExportDecodedSourceRoute::CpuWorking,
            )?)
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            ResolvedExportTransitionInput::Nested(
                prepared_export_nested_output(
                    inputs,
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?
                .clone(),
            )
        }
    })
}

fn transition_input_placement(
    input: &TimelineTransitionInputPlan,
) -> Option<TimelineClipExecutionRef> {
    match input {
        TimelineTransitionInputPlan::Transparent => None,
        TimelineTransitionInputPlan::Media(media) => Some(media.placement),
        TimelineTransitionInputPlan::SolidColor(solid) => Some(solid.placement),
        TimelineTransitionInputPlan::BasicTitle(title) => Some(title.placement),
        TimelineTransitionInputPlan::NestedSequence(nested) => Some(nested.placement),
    }
}

fn decoded_frame_resolution(frame: &CpuColorFrame) -> Resolution {
    let descriptor = frame.descriptor();
    Resolution { width: descriptor.width, height: descriptor.height }
}

fn project_export_affine(
    transform: [f32; 6],
    source_authoring: Resolution,
    source_sampled: Resolution,
    output_authoring: Resolution,
    output_sampled: Resolution,
    source_kind: &str,
) -> Result<[f32; 6], String> {
    project_affine_to_sampled_extents(
        transform,
        source_authoring,
        source_sampled,
        output_authoring,
        output_sampled,
    )
    .ok_or_else(|| format!("{source_kind} export transform geometry is invalid"))
}

fn project_export_picture_affine(
    transform: [f32; 6],
    source_to_display_affine: [f32; 6],
    source_authoring: Resolution,
    source_sampled: Resolution,
    output_authoring: Resolution,
    output_sampled: Resolution,
    source_kind: &str,
) -> Result<[f32; 6], String> {
    let interpreted = mondrian_core::compose_picture_affine(transform, source_to_display_affine)
        .ok_or_else(|| format!("{source_kind} picture interpretation geometry is invalid"))?;
    project_export_affine(
        interpreted,
        source_authoring,
        source_sampled,
        output_authoring,
        output_sampled,
        source_kind,
    )
}

fn lower_export_transition_input<'a>(
    closure: &PreparedExportVisualClosure,
    parent_node_id: PreparedVisualFrameNodeId,
    materialization: PreparedVisualMaterializationContract,
    resolution: Resolution,
    plan: &'a TimelineTransitionInputPlan,
    resolved: &'a ResolvedExportTransitionInput,
) -> Result<TimelineTransitionInput<'a>, String> {
    let author_resolution = materialization.author_resolution();
    Ok(match (plan, resolved) {
        (TimelineTransitionInputPlan::Transparent, ResolvedExportTransitionInput::Transparent) => {
            TimelineTransitionInput::Transparent
        }
        (
            TimelineTransitionInputPlan::Media(media),
            ResolvedExportTransitionInput::Decoded(frame),
        ) => {
            let transform = project_export_picture_affine(
                media.transform,
                frame.picture_geometry.source_to_display_affine(),
                frame.source_resolution,
                frame.extent(),
                author_resolution,
                resolution,
                "Transition media",
            )?;
            TimelineTransitionInput::Media(TimelineMediaLayer {
                frame: frame.cpu_frame()?,
                opacity: media.opacity,
                blend_mode: media.blend_mode,
                transform,
                effect_graph: media.effect_graph.clone(),
                frame_seed: media.frame_seed,

                processor_input_plan: processor_sources::clip_input_plan(
                    export_visual_node(closure, parent_node_id)?.program(),
                    export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                    media.placement,
                    &media.effect_graph,
                )?,
            })
        }
        (
            TimelineTransitionInputPlan::NestedSequence(nested),
            ResolvedExportTransitionInput::Nested(frame),
        ) => {
            let child_id = export_nested_child(
                closure,
                parent_node_id,
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let source_resolution = export_visual_node(closure, child_id)?.author_resolution();
            let transform = project_export_affine(
                nested.transform,
                source_resolution,
                decoded_frame_resolution(frame),
                author_resolution,
                resolution,
                "Transition nested Sequence",
            )?;
            TimelineTransitionInput::Media(TimelineMediaLayer {
                frame,
                opacity: nested.opacity,
                blend_mode: nested.blend_mode,
                transform,
                effect_graph: nested.effect_graph.clone(),
                frame_seed: nested.frame_seed,

                processor_input_plan: processor_sources::clip_input_plan(
                    export_visual_node(closure, parent_node_id)?.program(),
                    export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                    nested.placement,
                    &nested.effect_graph,
                )?,
            })
        }
        (
            TimelineTransitionInputPlan::BasicTitle(title),
            ResolvedExportTransitionInput::BasicTitle(resolved),
        ) => TimelineTransitionInput::Media(TimelineMediaLayer {
            frame: &resolved.frame,
            opacity: title.opacity,
            blend_mode: title.blend_mode,
            transform: resolved.transform,
            effect_graph: title.effect_graph.clone(),
            frame_seed: title.frame_seed,

            processor_input_plan: processor_sources::title_input_plan(
                export_visual_node(closure, parent_node_id)?.program(),
                export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                title.placement,
                &title.effect_graph,
                resolved.source_geometry,
            )?,
        }),
        (
            TimelineTransitionInputPlan::SolidColor(solid),
            ResolvedExportTransitionInput::SolidColor,
        ) => {
            let transform = project_export_affine(
                solid.transform,
                author_resolution,
                resolution,
                author_resolution,
                resolution,
                "Transition solid color",
            )?;
            TimelineTransitionInput::SolidColor(TimelineSolidColorLayer {
                color: solid.color,
                opacity: solid.opacity,
                blend_mode: solid.blend_mode,
                transform,
                effect_graph: solid.effect_graph.clone(),
                frame_seed: solid.frame_seed,

                processor_input_plan: processor_sources::clip_input_plan(
                    export_visual_node(closure, parent_node_id)?.program(),
                    export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                    solid.placement,
                    &solid.effect_graph,
                )?,
            })
        }
        (plan, ResolvedExportTransitionInput::Temporal(temporal)) => {
            let (opacity, blend_mode, transform) = match plan {
                TimelineTransitionInputPlan::Media(media) => {
                    (media.opacity, media.blend_mode, media.transform)
                }
                TimelineTransitionInputPlan::NestedSequence(nested) => {
                    (nested.opacity, nested.blend_mode, nested.transform)
                }
                TimelineTransitionInputPlan::SolidColor(solid) => {
                    (solid.opacity, solid.blend_mode, solid.transform)
                }
                TimelineTransitionInputPlan::BasicTitle(title) => {
                    (title.opacity, title.blend_mode, title.transform)
                }
                TimelineTransitionInputPlan::Transparent => {
                    return Err("transparent Transition input cannot own temporal pixels".to_owned())
                }
            };
            let transform = project_export_picture_affine(
                transform,
                temporal.source_to_display_affine,
                temporal.source_resolution,
                decoded_frame_resolution(&temporal.frame),
                author_resolution,
                resolution,
                "Transition temporal source",
            )?;
            TimelineTransitionInput::Media(TimelineMediaLayer {
                frame: &temporal.frame,
                opacity,
                blend_mode,
                transform,
                effect_graph: identity_compiled_effect_graph().ok_or_else(|| {
                    "renderer could not prepare the identity Effect graph".to_owned()
                })?,
                frame_seed: 0,

                processor_input_plan: None,
            })
        }
        _ => {
            return Err("Transition plan and resolved input diverged before compositing".to_owned())
        }
    })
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
    if route == ExportDecodedSourceRoute::GpuInput
        && !alpha_interpretation.requires_alpha_override()
        && !source_color.is_scene_linear()
        && !source_color.is_data_texture()
        && picture_geometry.scan() == mondrian_core::PictureScan::Progressive
        && dependency.source_video_stream.as_ref().is_some_and(|stream| {
            stream.camera_raw.is_none()
                && mondrian_media::PreviewCompactCpuYuvHint::from_pixel_format(stream.pixel_format)
                    .is_some()
        })
    {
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
