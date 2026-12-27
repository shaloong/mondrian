use super::*;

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
    pub(super) fn from_renderer(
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
    /// Spatial effect layers recorded by the GPU visual compositor.
    #[serde(default)]
    pub gpu_visual_spatial_effect_layers: u64,
    /// Deliverable frames retried on CPU after a source-local spatial route refusal.
    #[serde(default)]
    pub gpu_visual_spatial_cpu_retries: u64,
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
    /// Temporal demand batches completed as one device schedule.
    #[serde(default)]
    pub temporal_gpu_schedules: u64,
    /// Device passes recorded for completed temporal schedules.
    #[serde(default)]
    pub temporal_gpu_dispatches: u64,
    /// Temporal roots read back exactly once at the host boundary.
    #[serde(default)]
    pub temporal_gpu_readbacks: u64,
    /// Temporal batches that kept the scalar executor after a device refusal.
    #[serde(default)]
    pub temporal_gpu_cpu_fallbacks: u64,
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
    /// At least one selected visual closure requires a non-resident execution path.
    VisualClosureUnsupported,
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
