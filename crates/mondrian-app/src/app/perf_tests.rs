use super::performance_owner_closure::*;

#[cfg(feature = "validation")]
use super::audio_playback_acceptance::{
    evaluate_professional_audio_playback, AudioPlaybackMediaProbeReport,
    ProfessionalAudioPlaybackObservation, ProfessionalAudioRecoveryObservation,
    ProfessionalVideoReadinessObservation,
};
use super::playback_acceptance::{
    evaluate_playback_qualification, evaluate_professional_native_video_gpu_timing,
    evaluate_professional_playback, PlaybackDecodeExecutionEvidence,
    PresentedDecodeExecutionEvidence, PreviewCancellationRecoveryEvidence,
    PreviewPlaybackMediaProbeReport, PreviewPlaybackQualificationGateReport,
    PreviewPlaybackQualificationObservation, PreviewProcessMemoryEvidenceCollector,
    PreviewProcessMemoryEvidenceReport, PreviewProfessionalPlaybackGateReport,
    PreviewRuntimeAcceptanceEvidence, ProfessionalNativeVideoGpuTimingEvidence,
    ProfessionalPlaybackObservation, PROFESSIONAL_GPU_CANDIDATE_LIMIT_MS,
    PROFESSIONAL_MIN_ACCURATE_SEEKS, PROFESSIONAL_MIN_OBSERVED_DURATION_US,
    PROFESSIONAL_MIN_READY_BASIS_POINTS, PROFESSIONAL_MIN_VISIBLE_PERCENT,
    PROFESSIONAL_MIN_WARM_SEEKS, PROFESSIONAL_PLAYBACK_DECODE_P95_LIMIT_US,
    PROFESSIONAL_PLAYBACK_QUEUE_WAIT_P95_LIMIT_US, PROFESSIONAL_READY_TIMEOUT_MS,
    PROFESSIONAL_TOTAL_TIMEOUT_MS,
};
use super::playback_preview::{
    pump_playback_preview, PlaybackPreviewAdapter, PlaybackPreviewPumpOutcome,
};
use super::*;
#[path = "authoring_perf.rs"]
mod authoring_perf;
#[path = "perf_decode_progress.rs"]
mod perf_decode_progress;
use super::perf_process_memory;
use crate::app::headless_preview_presentation::{
    apply_headless_gpu_resource_facts, prepare_headless_preview_successor,
    stage_headless_preview_lookahead, HeadlessPreviewRuntime,
};
use crate::app::headless_realtime_playback::*;
use crate::app::headless_viewer_gpu::{
    HeadlessGpuCompletionDeadline, HeadlessNativeVideoImportGpuTimingFinalEvidence,
    HeadlessViewerGpuAdapter, HeadlessViewerGpuAdapterInfo, HeadlessViewerGpuExecution,
    HeadlessViewerGpuOutput,
};
use crate::app::native_video_import::resolve_playback_hardware_decode_admission;
use crate::app::preview_execution::PreviewDecodeExecutionSummary;
use crate::app::preview_runtime::{
    build_preview_color_health_report, build_preview_decode_performance_report,
    build_preview_decode_performance_report_with_required_access_modes,
    build_preview_render_performance_report, PreviewColorHealthReport, PreviewColorHealthSummary,
    PreviewColorHealthVerdict, PreviewDecodeAccessModeProfile, PreviewDecodeAccessModeProfiles,
    PreviewDecodeLatencyBuckets, PreviewDecodePerformanceArea, PreviewDecodePerformanceCheck,
    PreviewDecodePerformancePolicy, PreviewDecodePerformanceReport,
    PreviewDecodePerformanceSeverity, PreviewDecodePerformanceVerdict,
    PreviewDecodeWorkClassProfiles, PreviewDecodeWorkLatencyBuckets,
    PreviewDecodeWorkLatencyProfile, PreviewDiagnostics, PreviewProductionRuntime,
    PreviewRenderPerformanceReport, PreviewRenderPerformanceSeverity,
    PreviewRenderPerformanceVerdict, PREVIEW_DECODE_DEFAULT_SLOW_FRAME_BUDGET_US,
    PREVIEW_DECODE_PERFORMANCE_REPORT_SCHEMA_VERSION, PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US,
};
use crate::app::preview_validation_extent::{
    admit_preview_gpu_extent, PreviewGpuExtentRequirement,
};
use crate::app::ui_actions::TimelineSeekSource;
use crate::app::viewer_gpu_output_health::{
    build_health_report, evaluate_jsonl, ViewerGpuOutputBudget, ViewerGpuOutputHealthReport,
    ViewerGpuOutputHealthVerdict,
};

use crate::app_ui::panels::ViewerPreviewSource;
use crate::app_ui::preview::WindowPreviewAdapter;
use crate::app_ui::shell::AppUiAppRoot;
use anyhow::Context;
use mondrian_audio::AudioRuntimeResourceGrant;
use perf_decode_progress::PreviewDecodeExecutionJournal;
use perf_process_memory::ProfessionalProcessMemorySampler;
use serde::Serialize;
use std::cmp;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mondrian_core::types::{Rational, Resolution};
use mondrian_effects::{EffectNode, EffectNodeExt};
#[cfg(feature = "validation")]
use mondrian_media::AudioPlaybackSnapshot;
use mondrian_media::{
    probe_media_info, MediaInfo, PreviewDecodeAccessMode, PreviewDecodeExecutionStage,
    PreviewDecodeStageDurations, PreviewHardwareDecodeRequest, VideoCodecProfile,
    VideoColorDiagnostic, VideoColorDiagnosticIssueAggregate,
};
use mondrian_platform::{ProcessMemoryProbe, SystemPlatformService};
use mondrian_playback::{PlaybackClockPhaseErrorSummary, PlaybackEvidenceReport};
use mondrian_render_cache::TimelineRenderCacheDiagnostics;
use mondrian_renderer::profile::{GpuTimestampSample, GpuTimestampStageDurations};
use mondrian_renderer::{
    color::RenderColorStageDiagnostics, GpuCompositingDiagnostics,
    GpuCompositorTextureBindingDiagnostics, GpuCompositorUniformArenaDiagnostics,
    GpuViewerSpatialRuntimeDiagnostics, NativeVideoImportCpuTimings,
    NativeVideoImportGpuTimingDiagnostics, NativeVideoImportGpuTimingPolicy,
    ViewerGpuExecutionCpuStageTimings, NATIVE_VIDEO_IMPORT_GPU_TIMING_MAX_CAPACITY,
};
use mondrian_timeline::track::Track;
use mondrian_ui_core::tree::TreeWalker;
use mondrian_ui_core::types::Rect;
use mondrian_ui_renderer::DrawEncoder;
use mondrian_ui_theme::ThemePreset;

const PROFESSIONAL_NATIVE_VIDEO_GPU_IMPORTS_PER_CANDIDATE_BUDGET: usize = 4;
const PROFESSIONAL_NATIVE_VIDEO_GPU_CANDIDATE_OVERHEAD: usize = 128;
const PROFESSIONAL_NATIVE_VIDEO_GPU_OBSERVATION_CAPACITY_LIMIT: usize = 1_000_000;
const QUALIFIED_MAX_FRAME_DISPLACEMENT: u64 = 4;
const SEALED_REALTIME_4K60_FRAME_COUNT: usize = 600;
const SEALED_REALTIME_4K60_DECODE_P95_LIMIT_US: u64 = 50_000;
const SEALED_REALTIME_4K60_QUEUE_WAIT_P95_LIMIT_US: u64 = 10_000;
const SEALED_REALTIME_4K60_READY_TIMEOUT_MS: u64 = 30_000;
const SEALED_REALTIME_4K60_TOTAL_TIMEOUT_MS: u64 = 180_000;
const SEALED_REALTIME_4K60_SEEK_PROBES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalPlaybackQualification {
    Development,
    DevelopmentSoak,
    SealedRealtime4k60,
    ProfessionalLongRun,
}

impl ExternalPlaybackQualification {
    const fn is_professional(self) -> bool {
        matches!(self, Self::ProfessionalLongRun)
    }

    const fn is_sealed(self) -> bool {
        matches!(self, Self::SealedRealtime4k60 | Self::ProfessionalLongRun)
    }
}

fn ensure_sealed_realtime_4k60_media(media_info: &MediaInfo) -> anyhow::Result<()> {
    let video = media_info
        .primary_video()
        .context("sealed realtime 4K60 gate requires a primary video stream")?;
    anyhow::ensure!(
        video.width == 3840 && video.height == 2160,
        "sealed realtime 4K60 gate requires exact 3840x2160 media, probed {}x{}",
        video.width,
        video.height
    );
    anyhow::ensure!(
        video.frame_rate_proven && video.frame_rate.reduce() == Rational::FPS_60,
        "sealed realtime 4K60 gate requires a proven exact 60/1 frame rate, probed {}/{} (proven={})",
        video.frame_rate.num,
        video.frame_rate.den,
        video.frame_rate_proven
    );
    anyhow::ensure!(
        video.codec_profile == VideoCodecProfile::HevcMain10,
        "sealed realtime 4K60 gate requires HEVC Main10, probed {:?}",
        video.codec_profile
    );
    let sampling = video
        .proven_sampling()
        .context("sealed realtime 4K60 gate requires decoder-proven pixel format and bit depth")?;
    anyhow::ensure!(
        sampling.bit_depth >= 10,
        "sealed realtime 4K60 gate requires at least 10-bit media, probed {}-bit",
        sampling.bit_depth
    );
    Ok(())
}

fn commit_perf_media_probe(
    library: &AssetLibrary,
    path: &Path,
    media_info: MediaInfo,
) -> anyhow::Result<AssetId> {
    let canonical_path = std::fs::canonicalize(path)
        .with_context(|| format!("canonicalize performance media {}", path.display()))?;
    let source_fingerprint = mondrian_media::MediaFileFingerprint::capture(&canonical_path);
    let candidate = mondrian_assets::AssetMediaProbeCandidate::new(
        canonical_path,
        source_fingerprint,
        media_info,
    )?;
    Ok(library.commit_media_probe(candidate, None)?)
}

#[derive(Debug, Serialize)]
struct PerfCaseReport {
    case: &'static str,
    iterations: usize,
    samples_ms: Vec<u128>,
    avg_ms: u128,
    max_ms: u128,
    threshold_ms: u128,
    passed: bool,
}

#[derive(Debug, Serialize)]
struct ProjectPerfCaseEvidence<'a> {
    #[serde(flatten)]
    case: &'a PerfCaseReport,
    owner_closure: &'a PerfOwnerClosureReport,
}

#[derive(Debug, Serialize)]
struct AppUiScaleReport {
    scenario: &'static str,
    assets: usize,
    clips: usize,
    effects: usize,
    resize_iterations: usize,
    playback_frames: usize,
    initial_paint_commands: usize,
    playback_paint_commands_max: usize,
    preview_diagnostics: PreviewDiagnostics,
    preview_color_report: PreviewColorHealthReport,
    preview_playback_diagnostics: PreviewDiagnostics,
    preview_playback_color_report: PreviewColorHealthReport,
    owner_closure: Option<PerfOwnerClosureReport>,
    cases: Vec<PerfCaseReport>,
}

fn app_ui_scale_color_gate_failures(
    preview: &PreviewColorHealthReport,
    playback: &PreviewColorHealthReport,
) -> Vec<&'static str> {
    [("preview", preview), ("playback", playback)]
        .into_iter()
        .filter_map(|(name, report)| {
            (report.verdict == PreviewColorHealthVerdict::Fail).then_some(name)
        })
        .collect()
}

#[derive(Debug, Serialize)]
struct PreviewMediaPerfReport {
    scenario: &'static str,
    frames: usize,
    cache_iterations: usize,
    headless_gpu: HeadlessViewerGpuExecutionSummary,
    media_color_issues: VideoColorDiagnosticIssueAggregate,
    preview_diagnostics: PreviewDiagnostics,
    preview_color_report: PreviewColorHealthReport,
    decode_failure_codes: Vec<&'static str>,
    render_failure_codes: Vec<&'static str>,
    preview_decode_report: PreviewDecodePerformanceReport,
    preview_render_report: Option<PreviewRenderPerformanceReport>,
    owner_closure: Option<PerfOwnerClosureReport>,
    cases: Vec<PerfCaseReport>,
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
struct PreviewReadinessCounts {
    ready: usize,
    loading: usize,
    stale: usize,
    unavailable: usize,
    /// Display-clock opportunities that elapsed before the harness could
    /// classify that exact authored frame.
    missed_deadline: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Default, PartialEq, Eq)]
struct HeadlessViewerGpuExtent {
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct NativeVideoGpuTimingCandidateKey {
    session_id: u64,
    candidate_token: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NativeVideoGpuTimingCandidateRecord {
    key: NativeVideoGpuTimingCandidateKey,
    submitted_imports: u64,
    scheduled_samples: u64,
    missing_samples: u64,
    dropped_samples: u64,
    published: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct NativeVideoGpuTimingSampleKey {
    session_id: u64,
    import_token: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NativeVideoGpuTimingSampleRecord {
    key: NativeVideoGpuTimingSampleKey,
    candidate: NativeVideoGpuTimingCandidateKey,
    yuv_decode_marker_bracket_us: u64,
    input_color_marker_bracket_us: u64,
    decode_fence_ready_at_admission: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
struct NativeVideoGpuMarkerTimingStatistics {
    samples: u64,
    p50_us: u64,
    p95_us: u64,
    mean_us: u64,
    max_us: u64,
}

impl NativeVideoGpuMarkerTimingStatistics {
    fn from_samples(samples: &[u64]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let sum = samples.iter().fold(0_u128, |total, sample| {
            total.saturating_add(u128::from(*sample))
        });
        Self {
            samples: samples.len() as u64,
            p50_us: percentile_sample_us(samples, 50),
            p95_us: percentile_sample_us(samples, 95),
            mean_us: (sum / samples.len() as u128).min(u128::from(u64::MAX)) as u64,
            max_us: samples.iter().copied().max().unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
struct NativeVideoGpuFenceReadinessStatistics {
    ready: u64,
    not_ready: u64,
    unknown: u64,
}

impl NativeVideoGpuFenceReadinessStatistics {
    fn record(&mut self, ready: Option<bool>) {
        match ready {
            Some(true) => self.ready = self.ready.saturating_add(1),
            Some(false) => self.not_ready = self.not_ready.saturating_add(1),
            None => self.unknown = self.unknown.saturating_add(1),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
struct NativeVideoGpuTimingAdapterReport {
    session_id: u64,
    candidate_receipts: u64,
    observation_capacity: usize,
    buffered_samples: usize,
    drained_samples: u64,
    adapter_overflow_samples: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
struct ProfessionalNativeVideoGpuTimingReport {
    adapter: NativeVideoGpuTimingAdapterReport,
    evidence: ProfessionalNativeVideoGpuTimingEvidence,
    yuv_decode_marker_bracket: NativeVideoGpuMarkerTimingStatistics,
    input_color_marker_bracket: NativeVideoGpuMarkerTimingStatistics,
    decode_fence_ready_at_admission: NativeVideoGpuFenceReadinessStatistics,
}

#[derive(Debug, Default)]
struct ActivationReadinessTiming {
    pcm_ready_at: Option<Instant>,
    video_ready_at: Option<Instant>,
}

#[derive(Debug, Serialize, Default)]
struct HeadlessViewerGpuExecutionSummary {
    #[serde(skip)]
    activation_readiness: Option<ActivationReadinessTiming>,
    adapter: Option<HeadlessViewerGpuAdapterInfo>,
    /// Newly rendered GPU submissions whose completion was observed.
    rendered_frames: usize,
    gpu_completion_observed_frames: usize,
    /// Newly rendered executions published as the exact current output.
    published_rendered_frames: usize,
    /// Completed executions released because their visual lifecycle was stale.
    released_rendered_frames: usize,
    /// Completed ticketless executions retained as immediate successors.
    prepared_successor_frames: usize,
    /// Bounded attempts to establish or observe the immediate successor.
    successor_preparation_attempts: usize,
    /// Attempts that found an already-prepared successor or retained one.
    successor_preparation_ready: usize,
    /// Completed executions rejected by an exact terminal Frame Delivery.
    terminal_rejected_rendered_frames: usize,
    /// Terminal-rejected rendered executions classified specifically as Late.
    late_rejected_rendered_frames: usize,
    /// Exact-current observations that reused an already-completed GPU output.
    published_cached_output_observations: usize,
    /// Cached executions released before publication.
    released_cached_frames: usize,
    /// Cached executions rejected by an exact terminal Frame Delivery.
    terminal_rejected_cached_frames: usize,
    /// Terminal-rejected cached executions classified specifically as Late.
    late_rejected_cached_frames: usize,
    /// Successful GPU-backed current-output observations, including repeated
    /// observation of a retained exact output.
    published_output_observations: usize,
    /// Successful GPU-backed publications that consumed an exact Frame Demand.
    presented_demand_completions: usize,
    /// Unique `(epoch, target_frame)` publication coverage. Reissued quality
    /// or handoff demands for the same frame cannot inflate this value.
    presented_unique_frame_completions: usize,
    /// Exact publication coverage of the declared continuous observation window.
    window_presented_unique_frame_completions: Option<usize>,
    #[serde(skip)]
    presented_frame_bindings: HashSet<(mondrian_playback::PlaybackEpoch, i64)>,
    output_extents: Vec<HeadlessViewerGpuExtent>,
    wall_duration_samples_us: Vec<u64>,
    record_submit_samples_us: Vec<u64>,
    completion_wait_samples_us: Vec<u64>,
    #[serde(skip)]
    input_prepare_samples_us: Vec<u64>,
    #[serde(skip)]
    native_video_import_samples: Vec<NativeVideoImportCpuTimings>,
    #[serde(skip)]
    working_composite_samples_us: Vec<u64>,
    #[serde(skip)]
    spatial_samples_us: Vec<u64>,
    #[serde(skip)]
    program_output_boundary_samples_us: Vec<u64>,
    #[serde(skip)]
    program_scopes_samples_us: Vec<u64>,
    #[serde(skip)]
    signal_monitoring_samples_us: Vec<u64>,
    #[serde(skip)]
    monitor_adaptation_samples_us: Vec<u64>,
    #[serde(skip)]
    display_calibration_samples_us: Vec<u64>,
    gpu_duration_samples_us: Vec<u64>,
    #[serde(skip)]
    gpu_stage_samples: Vec<GpuTimestampStageDurations>,
    #[serde(skip)]
    expected_gpu_timestamp_tokens: HashSet<u64>,
    #[serde(skip)]
    recorded_gpu_timestamp_tokens: HashSet<u64>,
    duplicate_expected_gpu_timestamp_tokens: usize,
    unmatched_gpu_timestamp_samples: usize,
    duplicate_gpu_timestamp_samples: usize,
    duplicate_gpu_timestamp_ownership: usize,
    missing_gpu_timestamp_frames: usize,
    gpu_timestamp_coverage_errors:
        Vec<mondrian_renderer::gpu_command::GpuPassTimestampCoverageError>,
    discarded_gpu_timestamp_frames: u64,
    fallback_count: usize,
    fallback_reasons: Vec<String>,
    stage_diagnostics: RenderColorStageDiagnostics,
    compositing_diagnostics: GpuCompositingDiagnostics,
    compositor_uniform_arena: Option<GpuCompositorUniformArenaDiagnostics>,
    compositor_texture_bindings: Option<GpuCompositorTextureBindingDiagnostics>,
    compositor_creative_luts: Option<mondrian_renderer::GpuCreativeLutCacheDiagnostics>,
    spatial_diagnostics: Option<GpuViewerSpatialRuntimeDiagnostics>,
    resource_pool_samples: Vec<mondrian_renderer::GpuColorFrameWgpuResourcePoolDiagnostics>,
    rendered_decode_execution: PreviewDecodeExecutionSummary,
    /// Decode execution carried only by newly rendered outputs that actually
    /// became the exact current Viewer output.
    published_rendered_decode_execution: PreviewDecodeExecutionSummary,
    native_import_contract_pools_peak: usize,
    native_import_bridge_entries_peak: usize,
    /// Sources retained after a completion while a later pipelined owner is
    /// still active. This is expected bounded residency, not a leak.
    native_import_pipelined_retained_sources_peak: usize,
    /// Sources still retained after the exact final active submission
    /// completed. Any non-zero value is an ownership leak.
    native_import_retained_sources_peak: usize,
    #[serde(skip)]
    native_video_gpu_timing_candidates: Vec<NativeVideoGpuTimingCandidateRecord>,
}

impl HeadlessViewerGpuExecutionSummary {
    fn record(
        &mut self,
        execution: HeadlessViewerGpuExecution,
        disposition: HeadlessGpuExecutionPublication,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
        self.native_import_contract_pools_peak = self
            .native_import_contract_pools_peak
            .max(execution.native_import_contract_pools);
        self.native_import_bridge_entries_peak = self
            .native_import_bridge_entries_peak
            .max(execution.native_import_bridge_entries);
        if execution.remaining_submissions_after_completion == 0 {
            self.native_import_retained_sources_peak = self
                .native_import_retained_sources_peak
                .max(execution.native_import_retained_sources);
        } else {
            self.native_import_pipelined_retained_sources_peak = self
                .native_import_pipelined_retained_sources_peak
                .max(execution.native_import_retained_sources);
        }
        if let Some(receipt) = execution.native_import_gpu_timing_receipt {
            self.native_video_gpu_timing_candidates
                .push(NativeVideoGpuTimingCandidateRecord {
                    key: NativeVideoGpuTimingCandidateKey {
                        session_id: receipt.session_id.get(),
                        candidate_token: receipt.candidate_token,
                    },
                    submitted_imports: receipt.submitted_imports,
                    scheduled_samples: receipt.scheduled_samples,
                    missing_samples: receipt.missing_samples,
                    dropped_samples: receipt.dropped_samples,
                    published: disposition == HeadlessGpuExecutionPublication::PublishedCurrent,
                });
        }
        let output_extent = HeadlessViewerGpuExtent {
            width: execution.output_width,
            height: execution.output_height,
        };
        if !self.output_extents.contains(&output_extent) {
            self.output_extents.push(output_extent);
        }
        self.rendered_frames = self.rendered_frames.saturating_add(1);
        match disposition {
            HeadlessGpuExecutionPublication::PublishedCurrent => {
                self.published_rendered_frames = self.published_rendered_frames.saturating_add(1);
            }
            HeadlessGpuExecutionPublication::Released => {
                self.released_rendered_frames = self.released_rendered_frames.saturating_add(1);
            }
            HeadlessGpuExecutionPublication::PreparedSuccessor => {
                self.prepared_successor_frames = self.prepared_successor_frames.saturating_add(1);
            }
            HeadlessGpuExecutionPublication::TerminalRejected(kind) => {
                self.terminal_rejected_rendered_frames =
                    self.terminal_rejected_rendered_frames.saturating_add(1);
                if kind == mondrian_playback::FrameDeliveryKind::Late {
                    self.late_rejected_rendered_frames =
                        self.late_rejected_rendered_frames.saturating_add(1);
                }
            }
        }
        if execution.gpu_completion_observed {
            self.gpu_completion_observed_frames =
                self.gpu_completion_observed_frames.saturating_add(1);
        }
        self.rendered_decode_execution.accumulate(execution.decode_execution);
        if disposition == HeadlessGpuExecutionPublication::PublishedCurrent {
            self.published_rendered_decode_execution.accumulate(execution.decode_execution);
        }
        self.wall_duration_samples_us.push(execution.duration_us);
        self.record_submit_samples_us.push(execution.record_submit_us);
        self.completion_wait_samples_us.push(execution.completion_wait_us);
        if let Some(timings) = execution.cpu_stage_timings {
            self.input_prepare_samples_us.push(timings.input_prepare_us);
            self.native_video_import_samples.push(timings.native_video_import);
            self.working_composite_samples_us.push(timings.working_composite_us);
            self.spatial_samples_us.push(timings.spatial_us);
            self.program_output_boundary_samples_us.push(timings.program_output_boundary_us);
            self.program_scopes_samples_us.push(timings.program_scopes_us);
            self.signal_monitoring_samples_us.push(timings.signal_monitoring_us);
            self.monitor_adaptation_samples_us.push(timings.monitor_adaptation_us);
            self.display_calibration_samples_us.push(timings.display_calibration_us);
        }
        if let Some(error) = execution.gpu_timestamp_coverage_error {
            self.gpu_timestamp_coverage_errors.push(error);
        }
        if let Some(token) = execution.gpu_timestamp_token {
            if !self.expected_gpu_timestamp_tokens.insert(token) {
                self.duplicate_expected_gpu_timestamp_tokens =
                    self.duplicate_expected_gpu_timestamp_tokens.saturating_add(1);
            }
        } else {
            self.missing_gpu_timestamp_frames = self.missing_gpu_timestamp_frames.saturating_add(1);
        }
        self.fallback_count = self.fallback_count.saturating_add(execution.fallback_reasons.len());
        self.fallback_reasons.extend(execution.fallback_reasons);
        if let Some(diagnostics) = execution.stage_diagnostics {
            self.stage_diagnostics.accumulate(diagnostics);
        }
        if let Some(diagnostics) = execution.compositing_diagnostics {
            self.compositing_diagnostics.accumulate(diagnostics);
        }
        if let Some(diagnostics) = execution.compositor_uniform_arena {
            self.compositor_uniform_arena = Some(diagnostics);
        }
        if let Some(diagnostics) = execution.compositor_texture_bindings {
            self.compositor_texture_bindings = Some(diagnostics);
        }
        if let Some(diagnostics) = execution.compositor_creative_luts {
            self.compositor_creative_luts = Some(diagnostics);
        }
        if let Some(diagnostics) = execution.spatial_diagnostics {
            self.spatial_diagnostics = Some(diagnostics);
        }
        self.resource_pool_samples.push(execution.resource_pool_diagnostics);
        if disposition == HeadlessGpuExecutionPublication::PublishedCurrent {
            self.record_published_output_observation(completed_demand);
        }
    }

    fn record_gpu_timings(&mut self, timings: &[GpuTimestampSample]) {
        for sample in timings {
            let token = sample.token.id();
            if !self.accept_gpu_timestamp_sample(token) {
                continue;
            }
            self.gpu_duration_samples_us.push(sample.elapsed_us);
            self.gpu_stage_samples.push(sample.stages);
        }
        self.finish_gpu_timestamp_reconciliation();
    }

    fn record_owned_gpu_timestamp_sample(&mut self, sample: &GpuTimestampSample) {
        if self.accept_gpu_timestamp_sample(sample.token.id()) {
            self.gpu_duration_samples_us.push(sample.elapsed_us);
            self.gpu_stage_samples.push(sample.stages);
        }
    }

    fn accept_gpu_timestamp_sample(&mut self, token: u64) -> bool {
        if self.recorded_gpu_timestamp_tokens.contains(&token) {
            self.duplicate_gpu_timestamp_samples =
                self.duplicate_gpu_timestamp_samples.saturating_add(1);
            return false;
        }
        if !self.expected_gpu_timestamp_tokens.remove(&token) {
            self.unmatched_gpu_timestamp_samples =
                self.unmatched_gpu_timestamp_samples.saturating_add(1);
            return false;
        }
        self.recorded_gpu_timestamp_tokens.insert(token);
        true
    }

    fn finish_gpu_timestamp_reconciliation(&mut self) {
        self.missing_gpu_timestamp_frames = self
            .missing_gpu_timestamp_frames
            .saturating_add(self.expected_gpu_timestamp_tokens.len());
        self.expected_gpu_timestamp_tokens.clear();
    }

    fn record_current_output_presentation(
        &mut self,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
        self.published_cached_output_observations =
            self.published_cached_output_observations.saturating_add(1);
        self.record_published_output_observation(completed_demand);
    }

    fn record_published_output_observation(
        &mut self,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
        self.published_output_observations = self.published_output_observations.saturating_add(1);
        if let Some(identity) = completed_demand {
            self.presented_demand_completions = self.presented_demand_completions.saturating_add(1);
            if self.presented_frame_bindings.insert((identity.epoch, identity.target_frame)) {
                self.presented_unique_frame_completions =
                    self.presented_unique_frame_completions.saturating_add(1);
            }
        }
    }

    fn seal_publication_window(
        &mut self,
        epoch: mondrian_playback::PlaybackEpoch,
        start_frame: i64,
        frames: usize,
    ) {
        self.window_presented_unique_frame_completions = Some(
            self.presented_frame_bindings
                .iter()
                .filter(|(published_epoch, frame)| {
                    *published_epoch == epoch
                        && *frame >= start_frame
                        && i128::from(*frame) - i128::from(start_frame) < frames as i128
                })
                .count(),
        );
    }

    fn p95_duration_us(&self) -> u64 {
        p95_sample_us(&self.gpu_duration_samples_us)
    }

    fn p95_gpu_stages(&self) -> GpuTimestampStageDurations {
        fn field(
            samples: &[GpuTimestampStageDurations],
            read: impl Fn(&GpuTimestampStageDurations) -> u64,
        ) -> u64 {
            p95_sample_us(&samples.iter().map(read).collect::<Vec<_>>())
        }

        GpuTimestampStageDurations {
            through_working_composite_us: field(&self.gpu_stage_samples, |sample| {
                sample.through_working_composite_us
            }),
            spatial_us: field(&self.gpu_stage_samples, |sample| sample.spatial_us),
            program_output_boundary_us: field(&self.gpu_stage_samples, |sample| {
                sample.program_output_boundary_us
            }),
            program_scopes_us: field(&self.gpu_stage_samples, |sample| sample.program_scopes_us),
            signal_monitoring_us: field(&self.gpu_stage_samples, |sample| {
                sample.signal_monitoring_us
            }),
            monitor_adaptation_us: field(&self.gpu_stage_samples, |sample| {
                sample.monitor_adaptation_us
            }),
            display_calibration_us: field(&self.gpu_stage_samples, |sample| {
                sample.display_calibration_us
            }),
        }
    }

    fn p95_record_submit_us(&self) -> u64 {
        p95_sample_us(&self.record_submit_samples_us)
    }

    fn p95_completion_wait_us(&self) -> u64 {
        p95_sample_us(&self.completion_wait_samples_us)
    }

    fn p95_wall_duration_us(&self) -> u64 {
        p95_sample_us(&self.wall_duration_samples_us)
    }

    fn p95_cpu_stages(&self) -> ViewerGpuExecutionCpuStageTimings {
        ViewerGpuExecutionCpuStageTimings {
            input_prepare_us: p95_sample_us(&self.input_prepare_samples_us),
            native_video_import: p95_native_video_import(&self.native_video_import_samples),
            working_composite_us: p95_sample_us(&self.working_composite_samples_us),
            spatial_us: p95_sample_us(&self.spatial_samples_us),
            program_output_boundary_us: p95_sample_us(&self.program_output_boundary_samples_us),
            program_scopes_us: p95_sample_us(&self.program_scopes_samples_us),
            signal_monitoring_us: p95_sample_us(&self.signal_monitoring_samples_us),
            monitor_adaptation_us: p95_sample_us(&self.monitor_adaptation_samples_us),
            display_calibration_us: p95_sample_us(&self.display_calibration_samples_us),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuTimestampSampleOwner {
    Unmatched,
    Exact(usize),
    Duplicate,
}

fn gpu_timestamp_sample_owner<'a>(
    token: u64,
    summaries: impl Iterator<Item = (usize, &'a HeadlessViewerGpuExecutionSummary)>,
) -> GpuTimestampSampleOwner {
    let mut owner = None;
    for (index, summary) in summaries {
        if !summary.expected_gpu_timestamp_tokens.contains(&token) {
            continue;
        }
        if owner.replace(index).is_some() {
            return GpuTimestampSampleOwner::Duplicate;
        }
    }
    owner.map_or(
        GpuTimestampSampleOwner::Unmatched,
        GpuTimestampSampleOwner::Exact,
    )
}

fn distribute_gpu_timestamp_samples(
    timings: &[GpuTimestampSample],
    summaries: &mut [&mut HeadlessViewerGpuExecutionSummary],
    evidence_owner: usize,
) {
    for sample in timings {
        let owner = gpu_timestamp_sample_owner(
            sample.token.id(),
            summaries.iter().enumerate().map(|(index, summary)| (index, &**summary)),
        );
        match owner {
            GpuTimestampSampleOwner::Exact(index) => {
                summaries[index].record_owned_gpu_timestamp_sample(sample);
            }
            GpuTimestampSampleOwner::Unmatched => {
                summaries[evidence_owner].unmatched_gpu_timestamp_samples =
                    summaries[evidence_owner].unmatched_gpu_timestamp_samples.saturating_add(1);
            }
            GpuTimestampSampleOwner::Duplicate => {
                summaries[evidence_owner].duplicate_gpu_timestamp_ownership =
                    summaries[evidence_owner].duplicate_gpu_timestamp_ownership.saturating_add(1);
            }
        }
    }
    for summary in summaries {
        summary.finish_gpu_timestamp_reconciliation();
    }
}

fn reconcile_native_video_gpu_timings(
    session_id: u64,
    renderer: &NativeVideoImportGpuTimingDiagnostics,
    candidates: impl IntoIterator<Item = NativeVideoGpuTimingCandidateRecord>,
    samples: impl IntoIterator<Item = NativeVideoGpuTimingSampleRecord>,
    adapter_dropped_samples: u64,
) -> ProfessionalNativeVideoGpuTimingReport {
    let mut candidate_records =
        HashMap::<NativeVideoGpuTimingCandidateKey, Vec<NativeVideoGpuTimingCandidateRecord>>::new(
        );
    for candidate in candidates {
        candidate_records.entry(candidate.key).or_default().push(candidate);
    }

    let mut evidence = ProfessionalNativeVideoGpuTimingEvidence {
        capability_supported: renderer.capability_supported,
        activated: renderer.activated,
        inactive_reason: renderer.inactive_reason.clone(),
        renderer_submitted_imports: renderer.submitted_imports,
        renderer_samples: renderer.samples,
        renderer_pending_samples: renderer.pending,
        renderer_missing_samples: renderer.missing,
        renderer_dropped_samples: renderer.dropped,
        adapter_dropped_samples,
        ..ProfessionalNativeVideoGpuTimingEvidence::default()
    };
    let mut accepted_candidates =
        HashMap::<NativeVideoGpuTimingCandidateKey, NativeVideoGpuTimingCandidateRecord>::new();
    let mut ambiguous_candidates = HashSet::new();
    for (key, records) in candidate_records {
        if records.len() > 1 {
            ambiguous_candidates.insert(key);
            evidence.duplicate_candidate_receipts = evidence
                .duplicate_candidate_receipts
                .saturating_add(records.len().saturating_sub(1) as u64);
        }
        if records.len() != 1 {
            evidence.orphan_candidate_receipts =
                evidence.orphan_candidate_receipts.saturating_add(records.len() as u64);
            continue;
        }
        let record = records[0];
        if record.key.session_id != session_id
            || checked_evidence_sum(&[
                record.scheduled_samples,
                record.missing_samples,
                record.dropped_samples,
            ]) != Some(record.submitted_imports)
        {
            evidence.orphan_candidate_receipts =
                evidence.orphan_candidate_receipts.saturating_add(1);
            continue;
        }
        evidence.receipt_candidates = evidence.receipt_candidates.saturating_add(1);
        evidence.receipt_submitted_imports =
            evidence.receipt_submitted_imports.saturating_add(record.submitted_imports);
        evidence.receipt_scheduled_samples =
            evidence.receipt_scheduled_samples.saturating_add(record.scheduled_samples);
        evidence.receipt_missing_samples =
            evidence.receipt_missing_samples.saturating_add(record.missing_samples);
        evidence.receipt_dropped_samples =
            evidence.receipt_dropped_samples.saturating_add(record.dropped_samples);
        if record.published && record.submitted_imports > 0 {
            evidence.published_native_candidates =
                evidence.published_native_candidates.saturating_add(1);
        }
        accepted_candidates.insert(key, record);
    }

    let mut observed_sample_keys = HashSet::new();
    let mut yuv_samples = Vec::new();
    let mut input_color_samples = Vec::new();
    let mut fence_readiness = NativeVideoGpuFenceReadinessStatistics::default();
    let mut candidate_sample_counts = HashMap::<NativeVideoGpuTimingCandidateKey, u64>::new();
    for sample in samples {
        if !observed_sample_keys.insert(sample.key) {
            evidence.duplicate_samples = evidence.duplicate_samples.saturating_add(1);
            continue;
        }
        evidence.observed_samples = evidence.observed_samples.saturating_add(1);
        if sample.key.session_id != session_id || sample.candidate.session_id != session_id {
            evidence.unmatched_samples = evidence.unmatched_samples.saturating_add(1);
            continue;
        }
        let Some(candidate) = accepted_candidates.get(&sample.candidate) else {
            if ambiguous_candidates.contains(&sample.candidate) {
                evidence.duplicate_sample_ownership =
                    evidence.duplicate_sample_ownership.saturating_add(1);
            } else {
                evidence.unmatched_samples = evidence.unmatched_samples.saturating_add(1);
            }
            continue;
        };
        if candidate.published && candidate.submitted_imports > 0 {
            evidence.published_native_samples = evidence.published_native_samples.saturating_add(1);
        }
        candidate_sample_counts
            .entry(sample.candidate)
            .and_modify(|count| *count = count.saturating_add(1))
            .or_insert(1);
        yuv_samples.push(sample.yuv_decode_marker_bracket_us);
        input_color_samples.push(sample.input_color_marker_bracket_us);
        fence_readiness.record(sample.decode_fence_ready_at_admission);
    }
    for (key, candidate) in &accepted_candidates {
        if candidate_sample_counts.get(key).copied().unwrap_or_default()
            != candidate.scheduled_samples
        {
            evidence.candidate_sample_count_mismatches =
                evidence.candidate_sample_count_mismatches.saturating_add(1);
        }
    }

    ProfessionalNativeVideoGpuTimingReport {
        adapter: NativeVideoGpuTimingAdapterReport::default(),
        evidence,
        yuv_decode_marker_bracket: NativeVideoGpuMarkerTimingStatistics::from_samples(&yuv_samples),
        input_color_marker_bracket: NativeVideoGpuMarkerTimingStatistics::from_samples(
            &input_color_samples,
        ),
        decode_fence_ready_at_admission: fence_readiness,
    }
}

impl HeadlessGpuExecutionObserver for HeadlessViewerGpuExecutionSummary {
    fn execution_completed(
        &mut self,
        execution: HeadlessViewerGpuExecution,
        disposition: HeadlessGpuExecutionDisposition,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
        self.record(execution, disposition, completed_demand);
    }

    fn current_output_presented(
        &mut self,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
        self.record_current_output_presentation(completed_demand);
    }

    fn av_activation_readiness(&mut self, pcm_ready: bool, video_ready: bool) {
        if let Some(timing) = &mut self.activation_readiness {
            if pcm_ready {
                timing.pcm_ready_at.get_or_insert_with(Instant::now);
            }
            if video_ready {
                timing.video_ready_at.get_or_insert_with(Instant::now);
            }
        }
    }

    fn successor_preparation(&mut self, ready: bool) {
        self.successor_preparation_attempts = self.successor_preparation_attempts.saturating_add(1);
        if ready {
            self.successor_preparation_ready = self.successor_preparation_ready.saturating_add(1);
        }
    }
}

fn checked_evidence_sum(values: &[u64]) -> Option<u64> {
    values.iter().try_fold(0_u64, |total, value| total.checked_add(*value))
}

fn build_native_video_gpu_timing_report(
    final_evidence: HeadlessNativeVideoImportGpuTimingFinalEvidence,
    summaries: &[&HeadlessViewerGpuExecutionSummary],
) -> ProfessionalNativeVideoGpuTimingReport {
    let HeadlessNativeVideoImportGpuTimingFinalEvidence { diagnostics, samples: raw_samples } =
        final_evidence;
    let session_id = diagnostics.session_id.get();
    let candidate_count = summaries.iter().fold(0_u64, |count, summary| {
        count.saturating_add(
            u64::try_from(summary.native_video_gpu_timing_candidates.len()).unwrap_or(u64::MAX),
        )
    });
    let candidates = summaries
        .iter()
        .flat_map(|summary| summary.native_video_gpu_timing_candidates.iter().copied());
    let sample_count = u64::try_from(raw_samples.len()).unwrap_or(u64::MAX);
    let samples = raw_samples.into_iter().map(|sample| NativeVideoGpuTimingSampleRecord {
        key: NativeVideoGpuTimingSampleKey {
            session_id: sample.session_id.get(),
            import_token: sample.import_token,
        },
        candidate: NativeVideoGpuTimingCandidateKey {
            session_id: sample.session_id.get(),
            candidate_token: sample.candidate_token,
        },
        yuv_decode_marker_bracket_us: sample.yuv_decode_marker_bracket_us,
        input_color_marker_bracket_us: sample.input_color_marker_bracket_us,
        decode_fence_ready_at_admission: sample.decode_fence_ready_at_admission,
    });
    let mut report = reconcile_native_video_gpu_timings(
        session_id,
        &diagnostics.renderer,
        candidates,
        samples,
        diagnostics.adapter_overflow_samples,
    );
    report.evidence.orphan_candidate_receipts = report
        .evidence
        .orphan_candidate_receipts
        .saturating_add(candidate_count.abs_diff(diagnostics.candidate_receipts));
    report.evidence.unmatched_samples = report
        .evidence
        .unmatched_samples
        .saturating_add(sample_count.abs_diff(diagnostics.drained_samples))
        .saturating_add(u64::try_from(diagnostics.buffered_samples).unwrap_or(u64::MAX));
    report.adapter = NativeVideoGpuTimingAdapterReport {
        session_id,
        candidate_receipts: diagnostics.candidate_receipts,
        observation_capacity: diagnostics.observation_capacity,
        buffered_samples: diagnostics.buffered_samples,
        drained_samples: diagnostics.drained_samples,
        adapter_overflow_samples: diagnostics.adapter_overflow_samples,
    };
    report
}

type HeadlessGpuExecutionPublication = HeadlessGpuExecutionDisposition;

fn headless_test_demand_identity(frame: i64) -> mondrian_playback::FrameDemandIdentity {
    let mut state = AppState::new();
    state.set_playback_frame_running(frame);
    state.pending_playback_frame_demand_identity().expect("test Frame Demand")
}

#[test]
fn current_headless_gpu_output_counts_as_a_cached_presentation() {
    let mut summary = HeadlessViewerGpuExecutionSummary::default();

    summary.record_current_output_presentation(None);

    assert_eq!(summary.rendered_frames, 0);
    assert_eq!(summary.published_cached_output_observations, 1);
    assert_eq!(summary.published_output_observations, 1);
    assert_eq!(summary.presented_demand_completions, 0);
}

#[test]
fn repeated_demands_for_one_epoch_frame_count_as_one_publication_coverage_unit() {
    let policy = mondrian_playback::PlaybackPolicy {
        pressure_window: 1,
        pressure_threshold: 1,
        ..mondrian_playback::PlaybackPolicy::default()
    };
    let mut engine =
        mondrian_playback::PlaybackEngine::new(Rational::new(1, 25), policy).expect("engine");
    let binding =
        mondrian_playback::PlaybackTimelineBinding::new(None, 1, Rational::new(1, 25), 100)
            .expect("timeline binding");
    engine
        .play_timeline(
            binding,
            FramePosition::new(17, Rational::new(1, 25)),
            mondrian_playback::MonotonicTimestamp::ZERO,
        )
        .expect("play");
    engine
        .complete_priming(
            mondrian_playback::ClockMaster::Synthetic,
            mondrian_playback::MonotonicTimestamp::ZERO,
        )
        .expect("initial priming");
    let first = engine.pending_frame_demand().expect("first demand").identity();
    let application = engine
        .observe_frame_delivery(
            mondrian_playback::FrameDeliveryCandidate::for_demand(
                first,
                mondrian_playback::FrameDeliveryKind::Late,
            )
            .complete_at(mondrian_playback::MonotonicTimestamp::ZERO),
        )
        .expect("pressure delivery");
    assert!(application.accepted());
    let second = engine
        .reissue_current_frame_demand_for_recovery(
            mondrian_playback::MonotonicTimestamp::ZERO,
            mondrian_playback::MonotonicTimestamp::from_duration(std::time::Duration::from_secs(1)),
        )
        .expect("explicit bounded recovery demand")
        .identity();
    assert_ne!(first.sequence, second.sequence);
    assert_eq!(
        (first.epoch, first.target_frame),
        (second.epoch, second.target_frame)
    );

    let mut summary = HeadlessViewerGpuExecutionSummary::default();
    summary.record_current_output_presentation(Some(first));
    summary.record_current_output_presentation(Some(second));

    assert_eq!(summary.presented_demand_completions, 2);
    assert_eq!(summary.presented_unique_frame_completions, 1);
    summary.seal_publication_window(first.epoch, 18, 1);
    assert_eq!(summary.window_presented_unique_frame_completions, Some(0));
    summary.seal_publication_window(first.epoch, 16, 1);
    assert_eq!(summary.window_presented_unique_frame_completions, Some(0));
    summary.seal_publication_window(first.epoch, 17, 1);
    assert_eq!(summary.window_presented_unique_frame_completions, Some(1));
    assert_eq!(summary.presented_unique_frame_completions, 1);
}

#[test]
fn gpu_timestamp_reconciliation_is_linear_and_preserves_evidence_classes() {
    let mut summary = HeadlessViewerGpuExecutionSummary::default();
    summary.expected_gpu_timestamp_tokens.extend([11, 12]);

    assert!(summary.accept_gpu_timestamp_sample(11));
    assert!(!summary.accept_gpu_timestamp_sample(11));
    assert!(!summary.accept_gpu_timestamp_sample(99));
    summary.finish_gpu_timestamp_reconciliation();

    assert_eq!(summary.duplicate_gpu_timestamp_samples, 1);
    assert_eq!(summary.unmatched_gpu_timestamp_samples, 1);
    assert_eq!(summary.missing_gpu_timestamp_frames, 1);
    assert!(summary.expected_gpu_timestamp_tokens.is_empty());
}

#[test]
fn gpu_timestamp_distribution_requires_exactly_one_phase_owner() {
    let mut preroll = HeadlessViewerGpuExecutionSummary::default();
    let mut main = HeadlessViewerGpuExecutionSummary::default();
    preroll.expected_gpu_timestamp_tokens.extend([1, 2]);
    main.expected_gpu_timestamp_tokens.extend([2, 3]);
    let summaries = [&preroll, &main];
    let owner = |token| {
        gpu_timestamp_sample_owner(
            token,
            summaries.iter().enumerate().map(|(index, summary)| (index, *summary)),
        )
    };

    assert_eq!(owner(1), GpuTimestampSampleOwner::Exact(0));
    assert_eq!(owner(3), GpuTimestampSampleOwner::Exact(1));
    assert_eq!(owner(9), GpuTimestampSampleOwner::Unmatched);
    assert_eq!(owner(2), GpuTimestampSampleOwner::Duplicate);
}

#[test]
fn native_video_gpu_timing_reconciliation_preserves_release_and_publication_semantics() {
    let session_id = 7;
    let published = NativeVideoGpuTimingCandidateRecord {
        key: NativeVideoGpuTimingCandidateKey { session_id, candidate_token: 11 },
        submitted_imports: 2,
        scheduled_samples: 2,
        missing_samples: 0,
        dropped_samples: 0,
        published: true,
    };
    let released = NativeVideoGpuTimingCandidateRecord {
        key: NativeVideoGpuTimingCandidateKey { session_id, candidate_token: 12 },
        submitted_imports: 1,
        scheduled_samples: 1,
        missing_samples: 0,
        dropped_samples: 0,
        published: false,
    };
    let sample =
        |import_token, candidate_token, yuv, color, fence| NativeVideoGpuTimingSampleRecord {
            key: NativeVideoGpuTimingSampleKey { session_id, import_token },
            candidate: NativeVideoGpuTimingCandidateKey { session_id, candidate_token },
            yuv_decode_marker_bracket_us: yuv,
            input_color_marker_bracket_us: color,
            decode_fence_ready_at_admission: fence,
        };
    let samples = [
        sample(101, 11, 10, 5, Some(true)),
        sample(102, 11, 30, 15, Some(false)),
        sample(103, 12, 20, 10, None),
    ];
    let renderer = NativeVideoImportGpuTimingDiagnostics {
        schema_version: 1,
        capability_supported: true,
        activated: true,
        inactive_reason: None,
        submitted_imports: 3,
        samples: 3,
        pending: 0,
        missing: 0,
        dropped: 0,
    };

    let report = reconcile_native_video_gpu_timings(
        session_id,
        &renderer,
        [published, released],
        samples,
        0,
    );

    assert_eq!(report.evidence.receipt_candidates, 2);
    assert_eq!(report.evidence.receipt_submitted_imports, 3);
    assert_eq!(report.evidence.observed_samples, 3);
    assert_eq!(report.evidence.published_native_candidates, 1);
    assert_eq!(report.evidence.published_native_samples, 2);
    assert_eq!(
        report.yuv_decode_marker_bracket,
        NativeVideoGpuMarkerTimingStatistics {
            samples: 3,
            p50_us: 20,
            p95_us: 30,
            mean_us: 20,
            max_us: 30,
        }
    );
    assert_eq!(
        report.input_color_marker_bracket,
        NativeVideoGpuMarkerTimingStatistics {
            samples: 3,
            p50_us: 10,
            p95_us: 15,
            mean_us: 10,
            max_us: 15,
        }
    );
    assert_eq!(
        report.decode_fence_ready_at_admission,
        NativeVideoGpuFenceReadinessStatistics { ready: 1, not_ready: 1, unknown: 1 }
    );
}

#[test]
fn native_video_gpu_timing_reconciliation_rejects_cross_candidate_count_swaps() {
    let session_id = 7;
    let candidate = |candidate_token, scheduled_samples| NativeVideoGpuTimingCandidateRecord {
        key: NativeVideoGpuTimingCandidateKey { session_id, candidate_token },
        submitted_imports: scheduled_samples,
        scheduled_samples,
        missing_samples: 0,
        dropped_samples: 0,
        published: true,
    };
    let sample = |import_token| NativeVideoGpuTimingSampleRecord {
        key: NativeVideoGpuTimingSampleKey { session_id, import_token },
        candidate: NativeVideoGpuTimingCandidateKey { session_id, candidate_token: 11 },
        yuv_decode_marker_bracket_us: 10,
        input_color_marker_bracket_us: 5,
        decode_fence_ready_at_admission: Some(true),
    };
    let renderer = NativeVideoImportGpuTimingDiagnostics {
        schema_version: 1,
        capability_supported: true,
        activated: true,
        inactive_reason: None,
        submitted_imports: 3,
        samples: 3,
        pending: 0,
        missing: 0,
        dropped: 0,
    };

    let report = reconcile_native_video_gpu_timings(
        session_id,
        &renderer,
        [candidate(11, 2), candidate(12, 1)],
        [sample(101), sample(102), sample(103)],
        0,
    );

    assert_eq!(
        report.evidence.renderer_samples,
        report.evidence.observed_samples
    );
    assert_eq!(
        report.evidence.receipt_scheduled_samples,
        report.evidence.observed_samples
    );
    assert_eq!(report.evidence.unmatched_samples, 0);
    assert_eq!(report.evidence.candidate_sample_count_mismatches, 2);
}

#[test]
fn native_video_gpu_timing_reconciliation_rejects_ambiguous_foreign_and_duplicate_evidence() {
    let session_id = 7;
    let duplicate = NativeVideoGpuTimingCandidateRecord {
        key: NativeVideoGpuTimingCandidateKey { session_id, candidate_token: 11 },
        submitted_imports: 1,
        scheduled_samples: 1,
        missing_samples: 0,
        dropped_samples: 0,
        published: true,
    };
    let foreign = NativeVideoGpuTimingCandidateRecord {
        key: NativeVideoGpuTimingCandidateKey { session_id: 8, candidate_token: 12 },
        ..duplicate
    };
    let invalid = NativeVideoGpuTimingCandidateRecord {
        key: NativeVideoGpuTimingCandidateKey { session_id, candidate_token: 13 },
        submitted_imports: 2,
        ..duplicate
    };
    let sample = |sample_session, import_token, candidate_session, candidate_token| {
        NativeVideoGpuTimingSampleRecord {
            key: NativeVideoGpuTimingSampleKey { session_id: sample_session, import_token },
            candidate: NativeVideoGpuTimingCandidateKey {
                session_id: candidate_session,
                candidate_token,
            },
            yuv_decode_marker_bracket_us: 10,
            input_color_marker_bracket_us: 5,
            decode_fence_ready_at_admission: Some(true),
        }
    };
    let samples = [
        sample(7, 101, 7, 11),
        sample(7, 101, 7, 11),
        sample(8, 102, 8, 12),
        sample(7, 103, 7, 99),
    ];
    let renderer = NativeVideoImportGpuTimingDiagnostics {
        schema_version: 1,
        capability_supported: true,
        activated: true,
        inactive_reason: None,
        submitted_imports: 3,
        samples: 3,
        pending: 0,
        missing: 0,
        dropped: 0,
    };

    let report = reconcile_native_video_gpu_timings(
        session_id,
        &renderer,
        [duplicate, duplicate, foreign, invalid],
        samples,
        2,
    );

    assert_eq!(report.evidence.receipt_candidates, 0);
    assert_eq!(report.evidence.duplicate_candidate_receipts, 1);
    assert_eq!(report.evidence.orphan_candidate_receipts, 4);
    assert_eq!(report.evidence.observed_samples, 3);
    assert_eq!(report.evidence.duplicate_samples, 1);
    assert_eq!(report.evidence.duplicate_sample_ownership, 1);
    assert_eq!(report.evidence.unmatched_samples, 2);
    assert_eq!(report.evidence.adapter_dropped_samples, 2);
    assert_eq!(report.yuv_decode_marker_bracket.samples, 0);
}

#[test]
fn headless_gpu_summary_separates_execution_publication_and_terminal_rejection() {
    let execution = |label: &str, token: u64, decode_execution: PreviewDecodeExecutionSummary| {
        HeadlessViewerGpuExecution {
            submission_id: token,
            output: HeadlessViewerGpuOutput {
                resource_key: label.to_owned(),
                width: 960,
                height: 540,
            },
            output_width: 960,
            output_height: 540,
            duration_us: 1,
            record_submit_us: 1,
            completion_wait_us: 1,
            gpu_completion_observed: true,
            gpu_timestamp_token: Some(token),
            gpu_timestamp_coverage_error: None,
            cpu_stage_timings: Some(ViewerGpuExecutionCpuStageTimings::default()),
            native_import_gpu_timing_receipt: None,
            compositing_diagnostics: None,
            compositor_uniform_arena: None,
            compositor_texture_bindings: None,
            compositor_creative_luts: None,
            spatial_diagnostics: None,
            resource_pool_diagnostics: Default::default(),
            stage_diagnostics: None,
            fallback_reasons: Vec::new(),
            decode_execution,
            native_import_contract_pools: 0,
            native_import_bridge_entries: 0,
            native_import_retained_sources: 0,
            remaining_submissions_after_completion: 0,
        }
    };
    let native_decode = PreviewDecodeExecutionSummary {
        media_layers: 1,
        hardware_native_layers: 1,
        p010_10_bit_hardware_layers: 1,
        ..PreviewDecodeExecutionSummary::default()
    };
    let mut summary = HeadlessViewerGpuExecutionSummary::default();

    summary.record(
        execution("published", 1, native_decode),
        HeadlessGpuExecutionPublication::PublishedCurrent,
        Some(headless_test_demand_identity(7)),
    );
    summary.record(
        execution("released", 2, native_decode),
        HeadlessGpuExecutionPublication::Released,
        None,
    );
    summary.record(
        execution("prepared", 3, native_decode),
        HeadlessGpuExecutionPublication::PreparedSuccessor,
        None,
    );
    summary.record(
        execution("late", 4, native_decode),
        HeadlessGpuExecutionPublication::TerminalRejected(
            mondrian_playback::FrameDeliveryKind::Late,
        ),
        None,
    );
    assert_eq!(summary.rendered_frames, 4);
    assert_eq!(summary.published_rendered_frames, 1);
    assert_eq!(summary.prepared_successor_frames, 1);
    assert_eq!(summary.released_rendered_frames, 1);
    assert_eq!(summary.terminal_rejected_rendered_frames, 1);
    assert_eq!(summary.late_rejected_rendered_frames, 1);
    assert_eq!(summary.published_output_observations, 1);
    assert_eq!(summary.presented_demand_completions, 1);
    assert_eq!(summary.rendered_decode_execution.hardware_native_layers, 4);
    assert_eq!(
        summary.published_rendered_decode_execution.hardware_native_layers, 1,
        "prepared, released, or Late executions cannot become presented decode evidence"
    );
}

fn p95_native_video_import(samples: &[NativeVideoImportCpuTimings]) -> NativeVideoImportCpuTimings {
    fn field(
        samples: &[NativeVideoImportCpuTimings],
        read: impl Fn(&NativeVideoImportCpuTimings) -> u64,
    ) -> u64 {
        p95_sample_us(&samples.iter().map(read).collect::<Vec<_>>())
    }

    NativeVideoImportCpuTimings {
        source_validation_us: field(samples, |sample| sample.source_validation_us),
        bridge_acquire_us: field(samples, |sample| sample.bridge_acquire_us),
        pipeline_prepare_us: field(samples, |sample| sample.pipeline_prepare_us),
        yuv_record_us: field(samples, |sample| sample.yuv_record_us),
        color_stage_us: field(samples, |sample| sample.color_stage_us),
        resource_extract_us: field(samples, |sample| sample.resource_extract_us),
        submit_us: field(samples, |sample| sample.submit_us),
        total_us: field(samples, |sample| sample.total_us),
    }
}

fn p95_sample_us(samples: &[u64]) -> u64 {
    percentile_sample_us(samples, 95)
}

fn percentile_sample_us(samples: &[u64], percentile: usize) -> u64 {
    debug_assert!((1..=100).contains(&percentile));
    let mut samples = samples.to_vec();
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let rank = samples.len().saturating_mul(percentile).saturating_add(99) / 100;
    samples[rank.saturating_sub(1).min(samples.len() - 1)]
}

#[test]
fn headless_gpu_summary_records_distinct_executed_extents() {
    let mut summary = HeadlessViewerGpuExecutionSummary::default();
    for (width, height) in [(960, 540), (960, 540), (480, 270)] {
        summary.record(
            HeadlessViewerGpuExecution {
                submission_id: u64::from(width) << 32 | u64::from(height),
                output: HeadlessViewerGpuOutput {
                    resource_key: format!("test-{width}x{height}"),
                    width,
                    height,
                },
                output_width: width,
                output_height: height,
                duration_us: 1,
                record_submit_us: 1,
                completion_wait_us: 1,
                gpu_completion_observed: true,
                gpu_timestamp_token: Some(u64::from(width) << 32 | u64::from(height)),
                gpu_timestamp_coverage_error: None,
                cpu_stage_timings: Some(ViewerGpuExecutionCpuStageTimings::default()),
                native_import_gpu_timing_receipt: None,
                compositing_diagnostics: None,
                compositor_uniform_arena: None,
                compositor_texture_bindings: None,
                compositor_creative_luts: None,
                spatial_diagnostics: None,
                resource_pool_diagnostics: Default::default(),
                stage_diagnostics: None,
                fallback_reasons: Vec::new(),
                decode_execution: PreviewDecodeExecutionSummary::default(),
                native_import_contract_pools: 0,
                native_import_bridge_entries: 0,
                native_import_retained_sources: 0,
                remaining_submissions_after_completion: 0,
            },
            HeadlessGpuExecutionPublication::PublishedCurrent,
            Some(headless_test_demand_identity(i64::from(width))),
        );
    }

    assert_eq!(
        summary.output_extents,
        vec![
            HeadlessViewerGpuExtent { width: 960, height: 540 },
            HeadlessViewerGpuExtent { width: 480, height: 270 },
        ]
    );
}

#[test]
fn professional_frame_count_covers_duration_terminal_and_measurement_guard() {
    let frame_count =
        professional_min_frame_count_for_interval(40_000_000).expect("25 fps interval");
    let plan =
        continuous_playback_observation_plan(frame_count).expect("positive observation count");

    assert_eq!(frame_count, 45_002);
    assert_eq!(plan.advancing_intervals, 45_001);
    assert_eq!(plan.terminal_observations, 1);
    assert_eq!(
        plan.advancing_intervals + plan.terminal_observations,
        frame_count
    );
}

#[test]
fn professional_cpal_sequence_uses_proven_source_headroom_without_reaching_eof() {
    let interval_ns = 33_366_666;
    let sequence_frames =
        source_backed_sequence_frame_count(1_840_000_000, interval_ns).expect("1840-second source");
    let observation_frames = professional_min_frame_count_for_interval(interval_ns)
        .expect("professional observation")
        .saturating_add(
            usize::try_from(30_000_000_000u64.div_ceil(interval_ns))
                .expect("bounded evidence extension"),
        );

    assert_eq!(sequence_frames, 55_143);
    // The failed physical run reached its observation window at frame 71.
    // Reproduce that boundary so future fixture planning cannot silently trim
    // the source back to the old 30-second nominal guard.
    assert!(
        sequence_frames.saturating_sub(71) > observation_frames,
        "the measured startup offset must still leave the complete bounded observation window"
    );
    assert!(
        (sequence_frames as u128).saturating_mul(u128::from(interval_ns)) < 1_840_000_000_000,
        "the authored mark-out must stay within the probe-proven source duration"
    );
}

#[test]
fn professional_cpal_completion_requires_both_authoritative_durations() {
    let nominal_frames = professional_min_frame_count_for_interval(33_366_666)
        .expect("professional observation frame count");
    assert!(!professional_cpal_observation_complete(
        nominal_frames,
        nominal_frames.saturating_add(900),
        1_792_633_416,
        Some(Duration::from_micros(1_792_255_950)),
    ));
    assert!(!professional_cpal_observation_complete(
        nominal_frames,
        nominal_frames,
        PROFESSIONAL_MIN_OBSERVED_DURATION_US,
        Some(Duration::from_micros(
            PROFESSIONAL_MIN_OBSERVED_DURATION_US - 1,
        )),
    ));
    assert!(professional_cpal_observation_complete(
        nominal_frames,
        nominal_frames,
        PROFESSIONAL_MIN_OBSERVED_DURATION_US,
        Some(Duration::from_micros(PROFESSIONAL_MIN_OBSERVED_DURATION_US)),
    ));
}

#[test]
fn source_backed_sequence_rejects_missing_safe_frame_headroom() {
    let error = source_backed_sequence_frame_count(1, 1_000_000_000)
        .expect_err("sub-frame source must fail closed");
    assert!(error.to_string().contains("two safe complete timeline frames"));
}

#[test]
fn external_playback_does_not_author_unproven_startup_headroom() {
    assert_eq!(
        default_external_playback_sequence_frame_count(
            60,
            Duration::from_secs(30),
            33_366_667,
            None,
        ),
        60,
        "29.97 fps media without an exact frame count must stop at the requested window"
    );
    assert_eq!(
        default_external_playback_sequence_frame_count(
            120,
            Duration::from_secs(30),
            16_683_350,
            None,
        ),
        120,
        "59.94 fps media without an exact frame count must stop at the requested window"
    );
}

#[test]
fn external_playback_headroom_is_bounded_by_exact_source_frames() {
    assert_eq!(
        default_external_playback_sequence_frame_count(
            60,
            Duration::from_secs(30),
            33_333_333,
            Some(75),
        ),
        75
    );
    assert!(
        default_external_playback_sequence_frame_count(
            60,
            Duration::from_secs(30),
            33_333_333,
            Some(10_000),
        ) > 60
    );
}

#[test]
fn continuous_playback_observation_plan_rejects_an_empty_window() {
    assert!(continuous_playback_observation_plan(0).is_err());
}

#[test]
fn continuous_playback_opportunity_ledger_classifies_clock_gaps_once() {
    let epoch = headless_candidate_test_intent(0).epoch;
    let mut ledger =
        ContinuousPlaybackOpportunityLedger::new(epoch, 10, 4).expect("opportunity ledger");
    let mut readiness = PreviewReadinessCounts::default();

    ledger
        .record(
            epoch,
            10,
            HeadlessPreviewSample {
                current_gpu_ready: true,
                stale_output_available: false,
                unavailable: false,
            },
            &mut readiness,
        )
        .expect("first opportunity");
    ledger
        .record(
            epoch,
            12,
            HeadlessPreviewSample {
                current_gpu_ready: false,
                stale_output_available: true,
                unavailable: false,
            },
            &mut readiness,
        )
        .expect("post-gap opportunity");
    ledger
        .record(
            epoch,
            13,
            HeadlessPreviewSample {
                current_gpu_ready: true,
                stale_output_available: false,
                unavailable: false,
            },
            &mut readiness,
        )
        .expect("terminal opportunity");

    assert_eq!(ledger.observed_opportunities(), 3);
    assert_eq!(ledger.missed_opportunities(), 1);
    assert_eq!(ledger.classified_opportunities(), 4);
    assert_eq!(readiness.ready, 2);
    assert_eq!(readiness.stale, 1);
    assert_eq!(readiness.missed_deadline, 1);
    assert!(
        ledger
            .record(
                epoch,
                13,
                HeadlessPreviewSample {
                    current_gpu_ready: true,
                    stale_output_available: false,
                    unavailable: false,
                },
                &mut readiness,
            )
            .is_err(),
        "an already classified opportunity must not be sampled twice"
    );
}

#[test]
fn continuous_playback_opportunity_ledger_caps_a_gap_at_the_window_boundary() {
    let epoch = headless_candidate_test_intent(0).epoch;
    let mut ledger =
        ContinuousPlaybackOpportunityLedger::new(epoch, 10, 4).expect("opportunity ledger");
    let mut readiness = PreviewReadinessCounts::default();

    ledger
        .record(
            epoch,
            15,
            HeadlessPreviewSample {
                current_gpu_ready: true,
                stale_output_available: false,
                unavailable: false,
            },
            &mut readiness,
        )
        .expect("gap crossing the terminal boundary");

    assert!(ledger.is_complete());
    assert_eq!(ledger.classified_opportunities(), 4);
    assert_eq!(ledger.observed_opportunities(), 0);
    assert_eq!(ledger.missed_opportunities(), 4);
    assert_eq!(readiness.ready, 0);
    assert_eq!(readiness.missed_deadline, 4);
}

#[test]
fn continuous_playback_window_accepts_authored_end_with_one_missing_frame_opportunity() {
    let mut playback = PlaybackEvidenceCollector::default().report();
    playback.first_epoch = Some(7);
    playback.latest_epoch = Some(7);
    playback.observed_duration_us = 1_000_000;
    playback.clock_frame_advances.advanced_frames = 59;
    playback.clock_frame_advances.multi_frame_advances = 1;
    playback.clock_frame_advances.skipped_intermediate_frames = 1;
    let window = ContinuousPlaybackWindowEvidence {
        target_observations: 60,
        observed_observations: 59,
        required_duration_us: 1_000_000,
        start_frame: 0,
        terminal_frame: 59,
        planned_terminal_frame: 59,
        reached_natural_end: true,
        wall_duration_us: 1_000_000,
        playback,
    };
    let readiness = PreviewReadinessCounts {
        ready: 59,
        missed_deadline: 1,
        ..PreviewReadinessCounts::default()
    };

    let gate = evaluate_continuous_playback_window(&window, &readiness);

    assert!(gate.passed, "{:?}", gate.failures);
    assert!(gate.failures.is_empty());
}

#[test]
fn continuous_window_duration_and_startup_headroom_respect_frame_phase() {
    let frame_interval_ns = 16_683_333;

    assert_eq!(
        minimum_continuous_window_duration_us(7, frame_interval_ns),
        100_099
    );
    assert_eq!(
        startup_headroom_frames(Duration::from_secs(10), frame_interval_ns),
        600
    );
}

#[test]
fn source_full_playback_probe_authors_the_source_extent_at_unit_scale() {
    let mut sequence = Sequence::new("Source Full playback probe");
    let source_resolution = Resolution { width: 3840, height: 2160 };

    configure_preview_media_authored_output(
        &mut sequence,
        PreviewMediaAuthoredOutput::SourceFull,
        source_resolution,
    )
    .expect("configure source-Full authored output");

    assert_eq!(sequence.settings.resolution, source_resolution);
    assert_eq!(sequence.settings.preview.resolution_scale, 1.0);
}

#[test]
fn real_media_probe_rate_maps_to_the_nearest_supported_sequence_grid() {
    assert_eq!(
        canonical_preview_probe_sequence_frame_rate(Rational::new(724_800, 12_097))
            .expect("map the observed 59.916 fps cadence"),
        Rational::FPS_5994
    );
    assert!(canonical_preview_probe_sequence_frame_rate(Rational::new(48, 1)).is_err());
}

#[test]
fn pause_seek_resume_gate_requires_bounded_presentation_continuity() {
    let passing = evaluate_pause_seek_resume(
        12,
        12,
        100,
        112,
        Some(9),
        Some(9),
        3,
        1,
        PreviewReadinessCounts { ready: 12, ..PreviewReadinessCounts::default() },
    );
    assert!(passing.passed, "{:?}", passing.failures);

    let isolated_stale = evaluate_pause_seek_resume(
        12,
        12,
        100,
        112,
        Some(9),
        Some(9),
        3,
        1,
        PreviewReadinessCounts {
            ready: 11,
            stale: 1,
            ..PreviewReadinessCounts::default()
        },
    );
    assert!(isolated_stale.passed, "{:?}", isolated_stale.failures);

    let stale_burst = evaluate_pause_seek_resume(
        12,
        12,
        100,
        112,
        Some(9),
        Some(9),
        3,
        2,
        PreviewReadinessCounts {
            ready: 10,
            stale: 2,
            ..PreviewReadinessCounts::default()
        },
    );
    assert!(!stale_burst.passed);
    assert_eq!(stale_burst.failures, vec!["resume_presentation_continuity"]);
}

#[test]
fn playback_resize_gate_requires_geometry_change_and_bounded_presentation_continuity() {
    let full = HeadlessViewerGpuExtent { width: 3840, height: 2160 };
    let half = HeadlessViewerGpuExtent { width: 1920, height: 1080 };
    let evaluate = |window: PlaybackResizeWindow, end, advance, stale, runtime| {
        let mut timing = HeadlessRealtimeCoordinatorTiming::default();
        timing.maximum_frame_advance = advance;
        timing.max_consecutive_stale = stale;
        window.finish(end, &timing, true, &full, &runtime, &[runtime])
    };
    let passing = evaluate(resize_window(4, 1), 28, 4, 1, full);
    assert!(passing.passed, "{:?}", passing.failures);
    assert_eq!(passing.unique_presentation_extents, 4);
    assert_eq!(passing.readiness.ready, 7);
    assert_eq!(passing.readiness.stale, 1);

    let stale_burst = evaluate(resize_window(4, 2), 28, 4, 2, full);
    assert_eq!(stale_burst.failures, vec!["resize_presentation_continuity"]);

    let excessive_displacement = evaluate(
        resize_window(4, 0),
        33,
        QUALIFIED_MAX_FRAME_DISPLACEMENT + 1,
        0,
        full,
    );
    assert_eq!(
        excessive_displacement.failures,
        vec!["resize_frame_displacement_exceeded"]
    );

    let unchanged_geometry = evaluate(resize_window(1, 0), 28, 1, 0, full);
    assert!(!unchanged_geometry.passed);
    assert_eq!(
        unchanged_geometry.failures,
        vec!["viewer_geometry_unchanged"]
    );

    let capacity_scaled_gpu_output = evaluate(resize_window(4, 0), 28, 4, 0, half);
    assert!(capacity_scaled_gpu_output.passed);
    assert!(!capacity_scaled_gpu_output.authored_full_gpu_extent_executed);
    assert!(capacity_scaled_gpu_output.runtime_gpu_extents_valid);
}

fn resize_window(extents: u32, stale: u32) -> PlaybackResizeWindow {
    let mut window = PlaybackResizeWindow::new(8, 20);
    for index in 0..8 {
        record_resize_sample(&mut window, 17, 960 + index % extents, index < stale);
    }
    window
}

fn record_resize_sample(window: &mut PlaybackResizeWindow, epoch: u64, width: u32, stale: bool) {
    let bounds = Rect::new(0.0, 0.0, width as f32, 540.0);
    window.observe(
        bounds,
        mondrian_ui_widgets::ViewerPresentationGeometry {
            canvas_rect: bounds,
            visible_rect: bounds,
            presentation: mondrian_ui_widgets::ViewerExternalTexturePresentation::full_frame(
                width, 540,
            )
            .unwrap(),
        },
        epoch,
        HeadlessPreviewSample {
            current_gpu_ready: !stale,
            stale_output_available: stale,
            unavailable: false,
        },
    );
}

#[test]
fn playback_resize_gate_remembers_an_intermediate_epoch_change() {
    let mut window = PlaybackResizeWindow::new(3, 20);
    for (epoch, width) in [(17, 960), (18, 1280), (17, 960)] {
        record_resize_sample(&mut window, epoch, width, false);
    }
    let mut timing = HeadlessRealtimeCoordinatorTiming::default();
    timing.maximum_frame_advance = 1;
    let full = HeadlessViewerGpuExtent { width: 3840, height: 2160 };
    let evidence = window.finish(23, &timing, true, &full, &full, &[full]);
    assert_eq!(evidence.first_epoch, evidence.last_epoch);
    assert_eq!(evidence.failures, vec!["resize_epoch_changed"]);
}

#[test]
fn dual_video_gate_requires_two_layers_and_real_gpu_composite() {
    let full_extent = HeadlessViewerGpuExtent { width: 3840, height: 2160 };
    let passing = evaluate_multilayer_playback(
        2,
        10,
        20,
        0,
        10,
        &[HeadlessViewerGpuExtent { width: 3840, height: 2160 }],
        &full_extent,
        &full_extent,
    );
    assert!(passing.passed, "{:?}", passing.failures);

    let adaptive = evaluate_multilayer_playback(
        2,
        10,
        20,
        0,
        10,
        &[
            HeadlessViewerGpuExtent { width: 3840, height: 2160 },
            HeadlessViewerGpuExtent { width: 1920, height: 1080 },
            HeadlessViewerGpuExtent { width: 960, height: 540 },
        ],
        &full_extent,
        &full_extent,
    );
    assert!(adaptive.passed, "{:?}", adaptive.failures);
    assert!(adaptive.authored_full_gpu_extent_executed);
    assert!(adaptive.runtime_gpu_extents_valid);

    let passthrough = evaluate_multilayer_playback(
        2,
        10,
        10,
        10,
        0,
        &[HeadlessViewerGpuExtent { width: 3840, height: 2160 }],
        &full_extent,
        &full_extent,
    );
    assert!(!passthrough.passed);
    assert_eq!(
        passthrough.failures,
        vec![
            "multilayer_media_execution_incomplete",
            "multilayer_used_passthrough",
            "multilayer_native_composite_incomplete",
        ]
    );
}

#[test]
fn continuous_playback_window_reports_early_end_and_short_duration_without_bailing() {
    let mut playback = PlaybackEvidenceCollector::default().report();
    playback.first_epoch = Some(7);
    playback.latest_epoch = Some(7);
    playback.observed_duration_us = 900_000;
    playback.clock_frame_advances.advanced_frames = 58;
    let window = ContinuousPlaybackWindowEvidence {
        target_observations: 60,
        observed_observations: 59,
        required_duration_us: 1_000_000,
        start_frame: 0,
        terminal_frame: 58,
        planned_terminal_frame: 59,
        reached_natural_end: true,
        wall_duration_us: 900_000,
        playback,
    };
    let readiness = PreviewReadinessCounts { ready: 59, ..PreviewReadinessCounts::default() };

    let gate = evaluate_continuous_playback_window(&window, &readiness);

    assert!(!gate.passed);
    assert_eq!(
        gate.failures,
        vec![
            "wall_duration_below_window",
            "playback_evidence_duration_below_window",
            "natural_end_outside_authored_boundary",
            "observation_window_incomplete",
        ]
    );
}

#[test]
fn professional_playback_case_budget_includes_observation_and_bounded_overhead() {
    assert_eq!(
        professional_playback_case_budget_ms(45_001, 40_000_000),
        2_100_040
    );
}

#[test]
fn professional_native_video_gpu_timing_capacity_is_explicit_and_bounded() {
    assert_eq!(
        professional_native_video_gpu_timing_observation_capacity(45_001, 100)
            .expect("30-minute timing capacity"),
        (45_001 + 100 + PROFESSIONAL_NATIVE_VIDEO_GPU_CANDIDATE_OVERHEAD)
            * PROFESSIONAL_NATIVE_VIDEO_GPU_IMPORTS_PER_CANDIDATE_BUDGET
    );
    assert!(professional_native_video_gpu_timing_observation_capacity(
        PROFESSIONAL_NATIVE_VIDEO_GPU_OBSERVATION_CAPACITY_LIMIT,
        0,
    )
    .is_err());
}

#[derive(Debug, Serialize)]
struct PreviewMediaPlaybackPerfReport {
    scenario: &'static str,
    frames: usize,
    frame_interval_ns: u64,
    media_probe: PreviewPlaybackMediaProbeReport,
    authored_output: PreviewMediaAuthoredOutputEvidence,
    pause_seek_resume_probe: Option<PreviewPauseSeekResumeEvidence>,
    playback_resize_probe: Option<PreviewPlaybackResizeEvidence>,
    multilayer_playback: Option<PreviewMultilayerPlaybackEvidence>,
    readiness: PreviewReadinessCounts,
    headless_gpu_preroll: HeadlessViewerGpuExecutionSummary,
    /// GPU work owned by the uninterrupted playback window only.
    headless_gpu: HeadlessViewerGpuExecutionSummary,
    /// Bounded real-clock work that proves a quality selected at the end of
    /// the fixed window can materialize on the production GPU path.
    headless_gpu_adaptive_scale: HeadlessViewerGpuExecutionSummary,
    /// Settled seek/cancellation/final-candidate work after the window froze.
    headless_gpu_post_window: HeadlessViewerGpuExecutionSummary,
    /// Real GPU work performed while the production Viewer layout changes size.
    headless_gpu_resize: HeadlessViewerGpuExecutionSummary,
    cancellation_recovery_probe: Option<PreviewCancellationRecoveryEvidence>,
    real_media_gates: Option<PreviewExternalPlaybackGateReport>,
    qualification_media_gates: Option<PreviewPlaybackQualificationGateReport>,
    professional_media_gates: Option<PreviewProfessionalPlaybackGateReport>,
    media_color_issues: VideoColorDiagnosticIssueAggregate,
    continuous_preview_diagnostics: PreviewDiagnostics,
    preview_diagnostics: PreviewDiagnostics,
    preview_color_report: PreviewColorHealthReport,
    decode_failure_codes: Vec<&'static str>,
    render_failure_codes: Vec<&'static str>,
    preview_decode_report: PreviewDecodePerformanceReport,
    preview_render_report: Option<PreviewRenderPerformanceReport>,
    continuous_playback_window: ContinuousPlaybackWindowEvidence,
    coordinator_timing: HeadlessRealtimeCoordinatorTiming,
    playback_evidence: PlaybackEvidenceReport,
    process_memory_evidence: PreviewProcessMemoryEvidenceReport,
    native_video_gpu_timing: ProfessionalNativeVideoGpuTimingReport,
    owner_closure: Option<PerfOwnerClosureReport>,
    cases: Vec<PerfCaseReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewMediaAuthoredOutput {
    SequenceDefault,
    SourceFull,
}

#[derive(Debug, Serialize)]
struct PreviewMediaAuthoredOutputEvidence {
    mode: PreviewMediaAuthoredOutput,
    resolution: Resolution,
    resolution_scale: f32,
    full_extent: HeadlessViewerGpuExtent,
    runtime_minimum_scale: mondrian_playback::PreviewResolutionScale,
    runtime_minimum_extent: HeadlessViewerGpuExtent,
    full_extent_executed: bool,
}

#[derive(Debug, Serialize)]
struct PreviewPauseSeekResumeEvidence {
    requested_observations: usize,
    observed_observations: usize,
    start_frame: i64,
    end_frame: i64,
    first_epoch: Option<u64>,
    last_epoch: Option<u64>,
    maximum_frame_advance: u64,
    maximum_consecutive_stale: u64,
    allowed_stale_observations: usize,
    readiness: PreviewReadinessCounts,
    passed: bool,
    failures: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct PreviewPlaybackResizeEvidence {
    requested_observations: usize,
    observed_observations: usize,
    start_frame: i64,
    end_frame: i64,
    first_epoch: Option<u64>,
    last_epoch: Option<u64>,
    maximum_frame_advance: u64,
    maximum_consecutive_stale: u64,
    allowed_stale_observations: usize,
    unique_presentation_extents: usize,
    presentation_geometry_valid: bool,
    authored_output_unchanged: bool,
    readiness: PreviewReadinessCounts,
    authored_full_gpu_extent_executed: bool,
    runtime_gpu_extents_valid: bool,
    passed: bool,
    failures: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct PreviewMultilayerPlaybackEvidence {
    expected_layers_per_frame: u32,
    rendered_frames: usize,
    expected_media_layer_executions: u64,
    observed_media_layer_executions: u64,
    gpu_passthrough_frames: u64,
    gpu_native_composites: u64,
    authored_full_gpu_extent_executed: bool,
    runtime_gpu_extents_valid: bool,
    passed: bool,
    failures: Vec<&'static str>,
}

fn evaluate_pause_seek_resume(
    requested_observations: usize,
    observed_observations: usize,
    start_frame: i64,
    end_frame: i64,
    first_epoch: Option<u64>,
    last_epoch: Option<u64>,
    maximum_frame_advance: u64,
    maximum_consecutive_stale: u64,
    readiness: PreviewReadinessCounts,
) -> PreviewPauseSeekResumeEvidence {
    let mut failures = Vec::new();
    if observed_observations != requested_observations {
        failures.push("resume_observation_window_incomplete");
    }
    if end_frame <= start_frame {
        failures.push("resume_no_forward_progress");
    }
    if first_epoch.is_none() || first_epoch != last_epoch {
        failures.push("resume_epoch_changed");
    }
    if maximum_frame_advance == 0 || maximum_frame_advance > QUALIFIED_MAX_FRAME_DISPLACEMENT {
        failures.push("resume_frame_displacement_exceeded");
    }
    let allowed_stale_observations = requested_observations.div_ceil(12);
    if readiness.ready.saturating_add(readiness.stale) != requested_observations
        || readiness.stale > allowed_stale_observations
        || maximum_consecutive_stale > 1
        || readiness.loading > 0
        || readiness.unavailable > 0
        || readiness.missed_deadline > 0
    {
        failures.push("resume_presentation_continuity");
    }
    PreviewPauseSeekResumeEvidence {
        requested_observations,
        observed_observations,
        start_frame,
        end_frame,
        first_epoch,
        last_epoch,
        maximum_frame_advance,
        maximum_consecutive_stale,
        allowed_stale_observations,
        readiness,
        passed: failures.is_empty(),
        failures,
    }
}

fn runtime_gpu_extents_are_valid(
    observed: &[HeadlessViewerGpuExtent],
    authored_full: &HeadlessViewerGpuExtent,
    runtime_minimum: &HeadlessViewerGpuExtent,
) -> bool {
    let allowed = [1_u32, 2, 4]
        .map(|divisor| HeadlessViewerGpuExtent {
            width: authored_full.width.div_ceil(divisor),
            height: authored_full.height.div_ceil(divisor),
        })
        .into_iter()
        // The resource decision is the finest admitted starting scale;
        // playback pressure may select an equal or coarser policy scale.
        .filter(|extent| {
            extent.width <= runtime_minimum.width && extent.height <= runtime_minimum.height
        })
        .collect::<Vec<_>>();
    !observed.is_empty() && observed.iter().all(|extent| allowed.contains(extent))
}

/// Accumulates only completed intervals. Geometry, clock and readiness
/// must refer to the same presentation attempt.
struct PlaybackResizeWindow {
    requested_observations: usize,
    start_frame: i64,
    observed_observations: usize,
    first_epoch: Option<u64>,
    last_epoch: Option<u64>,
    epoch_changed: bool,
    presentation_extents: HashSet<(u32, u32)>,
    presentation_geometry_valid: bool,
    readiness: PreviewReadinessCounts,
}

impl PlaybackResizeWindow {
    fn new(requested_observations: usize, start_frame: i64) -> Self {
        Self {
            requested_observations,
            start_frame,
            observed_observations: 0,
            first_epoch: None,
            last_epoch: None,
            epoch_changed: false,
            presentation_extents: HashSet::new(),
            presentation_geometry_valid: true,
            readiness: PreviewReadinessCounts::default(),
        }
    }

    fn observe(
        &mut self,
        bounds: Rect,
        geometry: mondrian_ui_widgets::ViewerPresentationGeometry,
        epoch: u64,
        sample: HeadlessPreviewSample,
    ) {
        self.presentation_extents.insert((
            geometry.presentation.output_width,
            geometry.presentation.output_height,
        ));
        let visible = geometry.visible_rect;
        self.presentation_geometry_valid &= visible.width > 0.0
            && visible.height > 0.0
            && visible.x >= bounds.x
            && visible.y >= bounds.y
            && visible.x + visible.width <= bounds.x + bounds.width
            && visible.y + visible.height <= bounds.y + bounds.height;
        self.epoch_changed |= *self.first_epoch.get_or_insert(epoch) != epoch;
        self.last_epoch = Some(epoch);
        self.observed_observations = self.observed_observations.saturating_add(1);
        record_headless_preview_readiness(&mut self.readiness, sample);
    }

    fn finish(
        self,
        end_frame: i64,
        timing: &HeadlessRealtimeCoordinatorTiming,
        authored_output_unchanged: bool,
        authored_full_extent: &HeadlessViewerGpuExtent,
        expected_runtime_extent: &HeadlessViewerGpuExtent,
        gpu_output_extents: &[HeadlessViewerGpuExtent],
    ) -> PreviewPlaybackResizeEvidence {
        let Self {
            requested_observations,
            observed_observations,
            start_frame,
            first_epoch,
            last_epoch,
            epoch_changed,
            presentation_extents,
            presentation_geometry_valid,
            readiness,
        } = self;
        let unique_presentation_extents = presentation_extents.len();
        let maximum_frame_advance = timing.maximum_frame_advance;
        let maximum_consecutive_stale = timing.max_consecutive_stale;
        let mut failures = Vec::new();
        if observed_observations != requested_observations {
            failures.push("resize_observation_window_incomplete");
        }
        if end_frame <= start_frame {
            failures.push("resize_no_forward_progress");
        }
        if maximum_frame_advance == 0 || maximum_frame_advance > QUALIFIED_MAX_FRAME_DISPLACEMENT {
            failures.push("resize_frame_displacement_exceeded");
        }
        if first_epoch.is_none() || epoch_changed {
            failures.push("resize_epoch_changed");
        }
        if unique_presentation_extents < 2 {
            failures.push("viewer_geometry_unchanged");
        }
        if !presentation_geometry_valid {
            failures.push("viewer_geometry_invalid");
        }
        if !authored_output_unchanged {
            failures.push("authored_output_changed_during_resize");
        }
        let allowed_stale_observations = requested_observations.div_ceil(8);
        if readiness.ready.saturating_add(readiness.stale) != requested_observations
            || readiness.stale > allowed_stale_observations
            || maximum_consecutive_stale > 1
            || readiness.loading > 0
            || readiness.unavailable > 0
            || readiness.missed_deadline > 0
        {
            failures.push("resize_presentation_continuity");
        }
        let authored_full_gpu_extent_executed = gpu_output_extents.contains(authored_full_extent);
        let runtime_gpu_extents_valid = runtime_gpu_extents_are_valid(
            gpu_output_extents,
            authored_full_extent,
            expected_runtime_extent,
        );
        if !runtime_gpu_extents_valid {
            failures.push("runtime_gpu_extent_invalid");
        }
        PreviewPlaybackResizeEvidence {
            requested_observations,
            observed_observations,
            start_frame,
            end_frame,
            first_epoch,
            last_epoch,
            maximum_frame_advance,
            maximum_consecutive_stale,
            allowed_stale_observations,
            unique_presentation_extents,
            presentation_geometry_valid,
            authored_output_unchanged,
            readiness,
            authored_full_gpu_extent_executed,
            runtime_gpu_extents_valid,
            passed: failures.is_empty(),
            failures,
        }
    }
}

fn evaluate_multilayer_playback(
    expected_layers_per_frame: u32,
    rendered_frames: usize,
    observed_media_layer_executions: u64,
    gpu_passthrough_frames: u64,
    gpu_native_composites: u64,
    gpu_output_extents: &[HeadlessViewerGpuExtent],
    authored_full_extent: &HeadlessViewerGpuExtent,
    expected_runtime_extent: &HeadlessViewerGpuExtent,
) -> PreviewMultilayerPlaybackEvidence {
    let expected_media_layer_executions =
        (rendered_frames as u64).saturating_mul(u64::from(expected_layers_per_frame));
    let mut failures = Vec::new();
    if rendered_frames == 0 {
        failures.push("multilayer_no_gpu_frames");
    }
    if expected_layers_per_frame < 2
        || observed_media_layer_executions != expected_media_layer_executions
    {
        failures.push("multilayer_media_execution_incomplete");
    }
    if gpu_passthrough_frames > 0 {
        failures.push("multilayer_used_passthrough");
    }
    if gpu_native_composites < rendered_frames as u64 {
        failures.push("multilayer_native_composite_incomplete");
    }
    let authored_full_gpu_extent_executed = gpu_output_extents.contains(authored_full_extent);
    let runtime_gpu_extents_valid = runtime_gpu_extents_are_valid(
        gpu_output_extents,
        authored_full_extent,
        expected_runtime_extent,
    );
    if !runtime_gpu_extents_valid {
        failures.push("multilayer_runtime_gpu_extent_invalid");
    }
    PreviewMultilayerPlaybackEvidence {
        expected_layers_per_frame,
        rendered_frames,
        expected_media_layer_executions,
        observed_media_layer_executions,
        gpu_passthrough_frames,
        gpu_native_composites,
        authored_full_gpu_extent_executed,
        runtime_gpu_extents_valid,
        passed: failures.is_empty(),
        failures,
    }
}

#[derive(Debug, Clone, Serialize)]
struct ContinuousPlaybackWindowEvidence {
    target_observations: usize,
    observed_observations: usize,
    required_duration_us: u64,
    start_frame: i64,
    terminal_frame: i64,
    planned_terminal_frame: i64,
    reached_natural_end: bool,
    wall_duration_us: u64,
    playback: PlaybackEvidenceReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewNativeVideoGpuTimingPolicy {
    Disabled,
    Strict {
        observation_capacity: usize,
        ring_capacity: usize,
    },
}

impl PreviewNativeVideoGpuTimingPolicy {
    const fn renderer_policy(self) -> NativeVideoImportGpuTimingPolicy {
        match self {
            Self::Disabled => NativeVideoImportGpuTimingPolicy::Disabled,
            Self::Strict { ring_capacity, .. } => {
                NativeVideoImportGpuTimingPolicy::Enabled { capacity: ring_capacity }
            }
        }
    }

    const fn observation_capacity(self) -> usize {
        match self {
            Self::Disabled => 0,
            Self::Strict { observation_capacity, .. } => observation_capacity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaybackProbeLayers {
    Single,
    Dual,
    DualWithEffects,
}

impl PlaybackProbeLayers {
    fn count(self) -> u32 {
        match self {
            Self::Single => 1,
            Self::Dual | Self::DualWithEffects => 2,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PreviewMediaPlaybackProbeConfig {
    scenario: &'static str,
    frame_count: usize,
    sequence_frame_count: usize,
    frame_interval_ns: u64,
    playback_threshold_ms: u128,
    gpu_candidate_threshold_ms: u128,
    /// Scenario-specific recurring FFmpeg worker-execution bound.
    ///
    /// This must be the same authority used by the outer real-media gate;
    /// otherwise one report can pass 60 ms while its nested report silently
    /// evaluates the same samples against the unrelated 50 ms default.
    decode_slow_frame_budget_us: u64,
    ready_timeout: Duration,
    seek_probe_count: usize,
    seek_threshold_per_settled_ms: u128,
    resume_probe_frames: usize,
    resize_probe_frames: usize,
    layers: PlaybackProbeLayers,
    probe_cancellation_recovery: bool,
    native_video_gpu_timing: PreviewNativeVideoGpuTimingPolicy,
    absolute_deadline: Option<Instant>,
    authored_output: PreviewMediaAuthoredOutput,
    gpu_extent_requirement: PreviewGpuExtentRequirement,
}

#[derive(Debug, Clone, Serialize)]
struct PreviewExternalPlaybackGateReport {
    enabled: bool,
    continuous_window: Option<ContinuousPlaybackWindowGateReport>,
    playback_decode_p95_limit_us: u64,
    playback_decode_p95_observed_us: u64,
    playback_queue_wait_p95_limit_us: u64,
    playback_queue_wait_p95_observed_us: u64,
    min_visible_frames: usize,
    visible_frames: usize,
    min_ready_frames: usize,
    ready_frames: usize,
    min_ready_basis_points: usize,
    ready_basis_points: usize,
    /// Newly rendered GPU submissions whose completion was observed, whether
    /// or not their artifact retained publication authority.
    gpu_rendered_frames: usize,
    gpu_completion_observed_frames: usize,
    /// Newly rendered executions published as the exact current output.
    gpu_published_rendered_frames: usize,
    /// Completed executions retained under exact immediate-successor authority.
    gpu_prepared_successor_frames: usize,
    /// Completed executions released after their visual lifecycle became stale.
    gpu_released_rendered_frames: usize,
    /// Completed executions rejected by an exact terminal Frame Delivery.
    gpu_terminal_rejected_rendered_frames: usize,
    /// Terminal-rejected rendered executions classified specifically as Late.
    gpu_late_rejected_rendered_frames: usize,
    /// Exact-current observations that reused an already-completed GPU output.
    gpu_published_cached_output_observations: usize,
    /// Cached executions released before publication.
    gpu_released_cached_frames: usize,
    /// Cached executions rejected by an exact terminal Frame Delivery.
    gpu_terminal_rejected_cached_frames: usize,
    /// Terminal-rejected cached executions classified specifically as Late.
    gpu_late_rejected_cached_frames: usize,
    /// Successful exact-current GPU-backed output observations.
    gpu_published_output_observations: usize,
    /// Exact-current GPU-backed publications that consumed a Frame Demand.
    gpu_presented_demand_completions: usize,
    /// Unique `(epoch, target_frame)` coverage used by the publication gate.
    gpu_presented_unique_frame_completions: usize,
    gpu_timestamped_frames: usize,
    gpu_missing_timestamp_frames: usize,
    gpu_timestamp_coverage_errors:
        Vec<mondrian_renderer::gpu_command::GpuPassTimestampCoverageError>,
    gpu_discarded_timestamp_frames: u64,
    gpu_execution_p95_limit_us: u64,
    gpu_execution_p95_observed_us: u64,
    gpu_stage_p95_us: GpuTimestampStageDurations,
    gpu_record_submit_p95_us: u64,
    gpu_completion_wait_p95_us: u64,
    gpu_wall_duration_p95_us: u64,
    gpu_cpu_stage_p95_us: ViewerGpuExecutionCpuStageTimings,
    gpu_readback_stages: u64,
    gpu_blockers: u64,
    gpu_fallback_count: usize,
    delivery_phase_error_p95_limit_us: u64,
    audio_device_delivery_phase: PlaybackClockPhaseErrorSummary,
    synthetic_delivery_phase: PlaybackClockPhaseErrorSummary,
    unproven_presentable_deliveries: u64,
    phase_not_applicable_deliveries: u64,
    audio_underrun_recoveries: u64,
    playback_temporal_approximation_frames: u64,
    playback_temporal_mismatch_failures: u64,
    clock_advanced_frames: u64,
    max_clock_skipped_intermediate_frames: u64,
    clock_skipped_intermediate_frames: u64,
    evicted_playback_evidence_events: u64,
    cpu_frame_store_within_budget: bool,
    decoder_resource_store_within_budget: bool,
    cpu_frame_store_oversize_rejections: u64,
    passed: bool,
    failures: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
struct ContinuousPlaybackWindowGateReport {
    target_observations: usize,
    observed_observations: usize,
    missed_observations: usize,
    classified_readiness_observations: usize,
    required_duration_us: u64,
    wall_duration_us: u64,
    playback_evidence_duration_us: u64,
    start_frame: i64,
    terminal_frame: i64,
    planned_terminal_frame: i64,
    clock_advanced_frames: u64,
    reached_natural_end: bool,
    passed: bool,
    failures: Vec<&'static str>,
}

fn evaluate_continuous_playback_window(
    window: &ContinuousPlaybackWindowEvidence,
    readiness: &PreviewReadinessCounts,
) -> ContinuousPlaybackWindowGateReport {
    let classified_readiness_observations = readiness
        .ready
        .saturating_add(readiness.stale)
        .saturating_add(readiness.loading)
        .saturating_add(readiness.unavailable)
        .saturating_add(readiness.missed_deadline);
    let frame_displacement = window
        .terminal_frame
        .checked_sub(window.start_frame)
        .and_then(|value| u64::try_from(value).ok());
    let mut failures = Vec::new();
    if classified_readiness_observations > window.target_observations {
        failures.push("observation_count_exceeded_target");
    }
    if window.observed_observations.saturating_add(readiness.missed_deadline)
        != classified_readiness_observations
    {
        failures.push("readiness_opportunity_classification");
    }
    if window.wall_duration_us < window.required_duration_us {
        failures.push("wall_duration_below_window");
    }
    if window.playback.observed_duration_us < window.required_duration_us {
        failures.push("playback_evidence_duration_below_window");
    }
    if frame_displacement != Some(window.playback.clock_frame_advances.advanced_frames) {
        failures.push("clock_frame_displacement_mismatch");
    }
    if window.reached_natural_end && window.terminal_frame != window.planned_terminal_frame {
        failures.push("natural_end_outside_authored_boundary");
    }
    if classified_readiness_observations < window.target_observations {
        failures.push("observation_window_incomplete");
    }
    let same_epoch = window.playback.first_epoch.is_some()
        && window.playback.first_epoch == window.playback.latest_epoch;
    if !same_epoch {
        failures.push("playback_epoch_changed_within_window");
    }

    ContinuousPlaybackWindowGateReport {
        target_observations: window.target_observations,
        observed_observations: window.observed_observations,
        missed_observations: readiness.missed_deadline,
        classified_readiness_observations,
        required_duration_us: window.required_duration_us,
        wall_duration_us: window.wall_duration_us,
        playback_evidence_duration_us: window.playback.observed_duration_us,
        start_frame: window.start_frame,
        terminal_frame: window.terminal_frame,
        planned_terminal_frame: window.planned_terminal_frame,
        clock_advanced_frames: window.playback.clock_frame_advances.advanced_frames,
        reached_natural_end: window.reached_natural_end,
        passed: failures.is_empty(),
        failures,
    }
}

fn minimum_continuous_window_duration_us(
    advancing_intervals: usize,
    frame_interval_ns: u64,
) -> u64 {
    // The first observation can begin at any phase inside its current frame.
    // Crossing N frame boundaries therefore has a strict lower bound of
    // (N - 1) complete frame periods; the two exact frame coordinates and the
    // Engine displacement evidence prove the remaining boundary crossing.
    (advancing_intervals.saturating_sub(1) as u128)
        .saturating_mul(u128::from(frame_interval_ns))
        .checked_div(1_000)
        .unwrap_or(u128::MAX)
        .min(u128::from(u64::MAX)) as u64
}

fn startup_headroom_frames(ready_timeout: Duration, frame_interval_ns: u64) -> usize {
    if frame_interval_ns == 0 {
        return 0;
    }
    ready_timeout
        .as_nanos()
        .saturating_add(u128::from(frame_interval_ns).saturating_sub(1))
        .checked_div(u128::from(frame_interval_ns))
        .unwrap_or(u128::MAX)
        .min(usize::MAX as u128) as usize
}

#[derive(Debug, Serialize)]
struct ViewerGpuOutputHealthSmokeReport {
    scenario: &'static str,
    report: ViewerGpuOutputHealthReport,
}

const VIEWER_GPU_OUTPUT_BUDGET_SCENARIO: &str = "viewer_gpu_output_budget";
const VIEWER_GPU_OUTPUT_DISPLAY_BASELINE_SCENARIO: &str = "viewer_gpu_output_display_baseline";

fn perf_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(target_os = "macos")]
fn run_macos_graphics_test_entry(test_name: &str) -> anyhow::Result<bool> {
    const CHILD: &str = "MONDRIAN_MACOS_GRAPHICS_PERF_TEST_CHILD";
    if std::env::var(CHILD).is_ok_and(|value| value == test_name) {
        // Only this exact test runs in the fresh child. Establish the same
        // process-lifetime policy as the product before creating any owners.
        mondrian_platform::prepare_graphics_process()?;
        return Ok(false);
    }
    // Never change the parent libtest process: other tests can own native
    // resources there, and the unspecified role cannot be restored publicly.
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let parent_role = mondrian_platform::observe_macos_playback_task_role()?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            test_name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, test_name)
        .status()?;
    anyhow::ensure!(
        mondrian_platform::observe_macos_playback_task_role()? == parent_role,
        "isolated graphics test changed the parent process role"
    );
    anyhow::ensure!(status.success(), "isolated graphics test failed: {status}");
    Ok(true)
}

fn playback_diagnostic_tracing() -> Option<tracing::subscriber::DefaultGuard> {
    [
        "MONDRIAN_PREVIEW_WAIT_DIAGNOSTICS",
        "MONDRIAN_PLAYBACK_CPU_DIAGNOSTICS",
    ]
    .into_iter()
    .any(|key| std::env::var(key).is_ok_and(|value| value == "1"))
    .then(|| {
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .with_writer(std::io::stderr)
                .finish(),
        )
    })
}

fn env_usize_clamped(key: &str, default: usize, min: usize, max: usize) -> usize {
    env_usize(key, default).clamp(min, max)
}

fn env_u128(key: &str, default: u128) -> u128 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u128>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

fn perf_output_path() -> Option<PathBuf> {
    std::env::var_os("MONDRIAN_PERF_OUTPUT").map(PathBuf::from)
}

struct FreshJsonlEvidenceWriter {
    path: PathBuf,
    file: std::fs::File,
}

impl FreshJsonlEvidenceWriter {
    fn create(path: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !path.as_os_str().is_empty(),
            "performance evidence output path must not be empty"
        );
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "create performance evidence output directory {}",
                    parent.display()
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .with_context(|| {
                format!("open fresh performance evidence output {}", path.display())
            })?;
        Ok(Self { path, file })
    }

    fn write_json_line(&mut self, record_json: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !record_json.contains('\r') && !record_json.contains('\n'),
            "performance evidence record must occupy exactly one JSONL line"
        );
        self.file.write_all(record_json.as_bytes()).with_context(|| {
            format!(
                "write performance evidence record to {}",
                self.path.display()
            )
        })?;
        self.file.write_all(b"\n").with_context(|| {
            format!(
                "terminate performance evidence record in {}",
                self.path.display()
            )
        })?;
        self.file.flush().with_context(|| {
            format!(
                "flush performance evidence record to {}",
                self.path.display()
            )
        })
    }

    fn finish(mut self) -> anyhow::Result<()> {
        self.file.flush().with_context(|| {
            format!("flush performance evidence output {}", self.path.display())
        })?;
        self.file
            .sync_all()
            .with_context(|| format!("sync performance evidence output {}", self.path.display()))
    }
}

fn write_report_if_needed(report_json: &str) -> anyhow::Result<()> {
    if let Some(path) = perf_output_path() {
        let mut writer = FreshJsonlEvidenceWriter::create(path)?;
        writer.write_json_line(report_json)?;
        writer.finish()?;
    }
    Ok(())
}

#[test]
fn fresh_jsonl_evidence_writer_replaces_stale_records_and_flushes() -> anyhow::Result<()> {
    let root = std::env::temp_dir().join(format!(
        "mondrian-fresh-jsonl-writer-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let path = root.join("evidence.jsonl");
    fs::create_dir_all(&root)?;
    fs::write(&path, b"{\"stale\":true}\n")?;

    let mut writer = FreshJsonlEvidenceWriter::create(path.clone())?;
    writer.write_json_line("{\"run_id\":\"new-run\",\"ordinal\":1}")?;
    writer.finish()?;

    assert_eq!(
        fs::read_to_string(&path)?,
        "{\"run_id\":\"new-run\",\"ordinal\":1}\n"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn fresh_jsonl_evidence_writer_propagates_invalid_output_errors() -> anyhow::Result<()> {
    let root = std::env::temp_dir().join(format!(
        "mondrian-fresh-jsonl-writer-error-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir_all(&root)?;

    let error = match FreshJsonlEvidenceWriter::create(root.clone()) {
        Ok(_) => anyhow::bail!("opening a directory as JSONL evidence unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("open fresh performance evidence output"));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn performance_owner_closure_rejects_preview_without_real_render_cache() {
    let preview = HeadlessPreviewRuntime::new_without_workers_for_test();
    let closure = shutdown_perf_owners(
        vec![preview],
        None,
        AppState::new(),
        perf_shutdown_budget_ms(),
        false,
    );

    assert!(!closure.previews[0].render_cache_required);
    assert!(closure.validate().is_err());
}

#[test]
fn performance_owner_closure_accepts_real_render_cache_worker() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let preview = HeadlessPreviewRuntime::new_without_workers_for_test();
    install_perf_timeline_render_cache(&preview, temp.path())?;

    let closure = shutdown_perf_owners(
        vec![preview],
        None,
        AppState::new(),
        perf_shutdown_budget_ms(),
        false,
    );

    closure.validate()?;
    let render_cache = closure.previews[0]
        .render_cache_worker
        .context("real performance render-cache receipt missing")?;
    assert!(render_cache.worker_started);
    assert!(render_cache.worker_terminated);
    assert!(render_cache.all_workers_terminated);
    Ok(())
}

#[test]
fn performance_operation_error_retains_structured_owner_closure() {
    let closure = shutdown_perf_owners(
        Vec::<PreviewProductionRuntime<HeadlessViewerGpuOutput>>::new(),
        None,
        AppState::new(),
        perf_shutdown_budget_ms(),
        false,
    );
    let error = finish_perf_owner_run::<()>(Err(anyhow::anyhow!("intentional failure")), closure)
        .expect_err("operation failure must be retained");
    let detail = error.to_string();

    assert!(detail.contains("intentional failure"));
    assert!(detail.contains("owner_closure={"));
    assert!(detail.contains("\"all_resources_released\":true"));
}

#[test]
fn performance_owner_closure_rejects_duplicate_preview_slots() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let previews = vec![
        HeadlessPreviewRuntime::new_without_workers_for_test(),
        HeadlessPreviewRuntime::new_without_workers_for_test(),
    ];
    for (slot, preview) in previews.iter().enumerate() {
        install_perf_timeline_render_cache(preview, &temp.path().join(slot.to_string()))?;
    }
    let mut closure = shutdown_perf_owners(
        previews,
        None,
        AppState::new(),
        perf_shutdown_budget_ms(),
        false,
    );
    closure.validate()?;
    assert_eq!(closure.previews[0].owner_slot, 0);
    assert_eq!(closure.previews[1].owner_slot, 1);
    closure.previews[1] = closure.previews[0].clone();
    assert!(closure.validate().is_err());
    Ok(())
}

#[test]
fn performance_gpu_initialization_error_closes_existing_owners_fail_closed() {
    let error = run_with_perf_gpu_factory(
        AppState::new(),
        vec![HeadlessPreviewRuntime::new_without_workers_for_test()],
        || {
            Err(
                super::headless_execution_startup::HeadlessExecutionStartFailure::before_progress(
                    anyhow::anyhow!("intentional GPU initialization failure"),
                ),
            )
        },
        |_, _, _| Ok(()),
    )
    .expect_err("GPU initialization failure must retain exact existing-owner evidence");
    let raw = error.downcast_ref::<PerfStartupClosedFailure>().expect("typed startup receipt");
    assert!(raw.app.all_resources_released());
    assert!(raw.headless.all_created_resources_released());
    assert_eq!(raw.previews.len(), 1);
    let detail = format!("{error:#}");

    assert!(detail.contains("intentional GPU initialization failure"));
    assert!(detail.contains("startup_closure={"));
    assert!(detail.contains("\"created\":\"not_started\""));
    assert!(!detail.contains("gpu_owner_required"));
}

#[test]
fn performance_preview_construction_panic_still_consumes_app() {
    let error = match create_perf_preview_with(AppState::new(), || {
        panic!("injected Preview constructor")
    }) {
        Err(error) => error,
        Ok(_) => panic!("injected failure not reached"),
    };
    let detail = format!("{error:#}");
    assert!(detail.contains("injected Preview constructor"));
    assert!(detail.contains("\"preview_construction_unverified\":true"));
    assert!(detail.contains("\"app\":"));
    assert!(detail.contains("\"all_resources_released\":false"));
}

#[test]
fn performance_partial_preview_failure_keeps_partial_receipt_outside_normal_previews() {
    let error = match create_perf_preview_with(AppState::new(), || {
        HeadlessPreviewRuntime::try_start_with_checkpoint_for_test(0, |stage| {
            if stage == super::preview_runtime::PreviewStartupCheckpoint::Visual {
                panic!("injected partial Preview constructor");
            }
        })
    }) {
        Err(error) => error,
        Ok((app, runtime)) => {
            let _ = runtime.shutdown_and_wait();
            let _ = app.shutdown_for_endurance(Instant::now() + Duration::from_secs(5));
            panic!("injected failure not reached");
        }
    };
    let detail = error.to_string();
    let json = detail.split("startup_closure=").nth(1).expect("startup receipt");
    let receipt: serde_json::Value = serde_json::from_str(json).expect("exact startup JSON");
    assert_eq!(receipt["previews"], serde_json::json!([]));
    assert_eq!(receipt["preview_construction_unverified"], false);
    assert_eq!(receipt["preview_startup"]["schema_version"], 1);
    assert_eq!(
        receipt["preview_startup"]["inventory"]["visual"],
        "installed"
    );
}

#[test]
fn performance_opaque_operation_panic_still_consumes_owners() {
    struct PanickingDrop;
    impl Drop for PanickingDrop {
        fn drop(&mut self) {
            panic!("opaque destructor must not run");
        }
    }
    let error = run_with_perf_owners::<(), ()>(AppState::new(), Vec::new(), None, |_, _, _| {
        std::panic::panic_any(PanickingDrop);
    })
    .expect_err("operation remains failed after consuming cleanup");
    let detail = format!("{error:#}");
    assert!(detail.contains("performance operation panicked"));
    assert!(detail.contains("opaque_payload_abandoned=true"));
    assert!(detail.contains("owner_closure={"));
}

#[test]
fn persistent_cache_verification_requires_this_requests_lookup_and_hit() {
    let before = TimelineRenderCacheDiagnostics {
        lookup_submissions: 7,
        hits: 3,
        ..TimelineRenderCacheDiagnostics::default()
    };
    assert!(!persistent_cache_request_verified(before, before));
    assert!(!persistent_cache_request_verified(
        before,
        TimelineRenderCacheDiagnostics { lookup_submissions: 8, ..before }
    ));
    assert!(!persistent_cache_request_verified(
        before,
        TimelineRenderCacheDiagnostics { hits: 4, ..before }
    ));
    assert!(persistent_cache_request_verified(
        before,
        TimelineRenderCacheDiagnostics { lookup_submissions: 8, hits: 4, ..before }
    ));
}

fn preview_decode_hard_failures(report: &PreviewDecodePerformanceReport) -> Vec<&'static str> {
    let mut failures = Vec::new();
    if report.verdict != PreviewDecodePerformanceVerdict::Fail {
        return failures;
    }
    failures.extend(
        report
            .checks
            .iter()
            .filter(|check| {
                check.severity
                    == crate::app::preview_runtime::PreviewDecodePerformanceSeverity::Fail
            })
            .map(|check| check.code),
    );
    failures.extend(report.root_causes.iter().map(|root| root.code));
    failures.push("preview_decode_report_failed");
    failures.sort_unstable();
    failures.dedup();
    failures
}

fn preview_render_hard_failures(report: &PreviewRenderPerformanceReport) -> Vec<&'static str> {
    let mut failures = Vec::new();
    if report.verdict != PreviewRenderPerformanceVerdict::Fail {
        return failures;
    }
    failures.extend(
        report
            .checks
            .iter()
            .filter(|check| check.severity == PreviewRenderPerformanceSeverity::Fail)
            .map(|check| check.code),
    );
    failures.extend(
        report
            .root_causes
            .iter()
            .filter(|root| root.severity == PreviewRenderPerformanceSeverity::Fail)
            .map(|root| root.code),
    );
    failures.push("preview_render_report_failed");
    failures.sort_unstable();
    failures.dedup();
    failures
}

fn preview_decode_required_access_mode_failures(
    report: &PreviewDecodePerformanceReport,
) -> Vec<&'static str> {
    if report.summary.is_none() {
        return vec!["preview_decode_report_missing_summary"];
    };

    let mut failures = Vec::new();
    for check in &report.checks {
        if check.severity != crate::app::preview_runtime::PreviewDecodePerformanceSeverity::Fail {
            continue;
        }
        match check.code {
            "preview_decode_playback_cursor_sampled" => {
                failures.push("preview_decode_playback_cursor_not_sampled");
            }
            "preview_decode_playback_cursor_mode_local_sampled" => {
                failures.push("preview_decode_playback_cursor_cache_only");
            }
            "preview_decode_scrub_cursor_sampled" => {
                failures.push("preview_decode_scrub_cursor_not_sampled");
            }
            "preview_decode_scrub_cursor_mode_local_sampled" => {
                failures.push("preview_decode_scrub_cursor_cache_only");
            }
            "preview_decode_random_access_still_sampled" => {
                failures.push("preview_decode_random_access_still_not_sampled");
            }
            "preview_decode_random_access_still_mode_local_sampled" => {
                failures.push("preview_decode_random_access_still_cache_only");
            }
            _ => {}
        }
    }
    failures
}

fn preview_decode_access_mode_queue_wait_failures(
    report: &PreviewDecodePerformanceReport,
    access_modes: &[PreviewDecodeAccessMode],
) -> Vec<&'static str> {
    let Some(summary) = report.summary.as_ref() else {
        return vec!["preview_decode_report_missing_summary"];
    };

    let mut failures = Vec::new();
    for access_mode in access_modes {
        let profile =
            preview_decode_profile_for_access_mode(&summary.access_mode_profiles, *access_mode);
        if profile.queue_wait_max_us <= summary.slow_frame_budget_us {
            continue;
        }
        failures.push(preview_decode_access_mode_queue_wait_failure_code(
            *access_mode,
        ));
    }
    failures
}

fn preview_decode_profile_for_access_mode(
    profiles: &PreviewDecodeAccessModeProfiles,
    access_mode: PreviewDecodeAccessMode,
) -> PreviewDecodeAccessModeProfile {
    match access_mode {
        PreviewDecodeAccessMode::PlaybackCursor => profiles.playback_cursor,
        PreviewDecodeAccessMode::ScrubCursor => profiles.scrub_cursor,
        PreviewDecodeAccessMode::RandomAccessStillFrame => profiles.random_access_still,
    }
}

fn preview_decode_access_mode_queue_wait_failure_code(
    access_mode: PreviewDecodeAccessMode,
) -> &'static str {
    match access_mode {
        PreviewDecodeAccessMode::PlaybackCursor => {
            "preview_decode_playback_cursor_queue_wait_over_budget"
        }
        PreviewDecodeAccessMode::ScrubCursor => {
            "preview_decode_scrub_cursor_queue_wait_over_budget"
        }
        PreviewDecodeAccessMode::RandomAccessStillFrame => {
            "preview_decode_random_access_still_queue_wait_over_budget"
        }
    }
}

fn preview_playback_decode_failures(report: &PreviewDecodePerformanceReport) -> Vec<&'static str> {
    let mut failures = preview_decode_required_access_mode_failures(report);
    let mut scoped_fail_check = !failures.is_empty();
    for check in &report.checks {
        if check.severity != PreviewDecodePerformanceSeverity::Fail {
            continue;
        }
        let playback_scoped = check.code.starts_with("preview_decode_playback_")
            || matches!(
                check.code,
                "preview_decode_timeout_failures"
                    | "preview_decode_execution_resource_unavailable_failures"
                    | "preview_decode_forward_budget_exhausted_failures"
                    | "preview_decode_cancellation_gate"
                    | "preview_decode_broker_clock_regressions"
                    | "preview_decode_worker_queue_full_drops"
                    | "preview_decode_worker_disconnected_drops"
                    | "preview_decode_queue_invalid_access_mode_drops"
                    | "preview_decode_invalid_access_mode_requests"
            );
        if playback_scoped {
            failures.push(match check.code {
                "preview_decode_playback_cursor_queue_wait_p95_us" => {
                    "preview_decode_playback_cursor_queue_wait_over_budget"
                }
                code => code,
            });
            scoped_fail_check = true;
        }
    }
    if let Some(summary) = report.summary.as_ref()
        && decode_check_observed(report, "preview_decode_playback_cursor_queue_wait_p95_us")
            .is_some_and(|observed| observed > summary.slow_frame_budget_us)
    {
        failures.push("preview_decode_playback_cursor_queue_wait_over_budget");
    }
    for root in &report.root_causes {
        match root.code {
            "preview_decode_playback_session_not_reused"
            | "preview_decode_playback_without_locality"
            | "preview_decode_playback_sustained_pressure" => failures.push(root.code),
            _ => {}
        }
    }
    if scoped_fail_check && report.verdict == PreviewDecodePerformanceVerdict::Fail {
        failures.push("preview_decode_report_failed");
    }
    failures.sort_unstable();
    failures.dedup();
    failures
}

fn viewer_gpu_output_budget_from_env() -> ViewerGpuOutputBudget {
    ViewerGpuOutputBudget {
        min_records: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MIN_RECORDS", 1),
        min_ready: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MIN_READY", 1),
        max_failed: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_FAILED", 0),
        max_blocked: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_BLOCKED", 0),
        max_rejected: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_REJECTED", 0),
        max_degraded: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DEGRADED", 0),
        max_waiting: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_WAITING", u64::MAX),
        max_display_issues: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_ISSUES", 0),
        max_hdr_output_requires_hdr_surface: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_HDR_OUTPUT_REQUIRES_HDR_SURFACE",
            0,
        ),
        max_output_color_space_requires_surface_color_space: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_OUTPUT_COLOR_SPACE_REQUIRES_SURFACE_COLOR_SPACE",
            0,
        ),
        max_reconfigure_blocked_by_payload: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_RECONFIGURE_BLOCKED_BY_PAYLOAD",
            0,
        ),
        max_unsupported_presentation_intent: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNSUPPORTED_PRESENTATION_INTENT",
            0,
        ),
        max_unsupported_surface_contract: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNSUPPORTED_SURFACE_CONTRACT",
            0,
        ),
        max_os_display_profile_unsupported: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_OS_DISPLAY_PROFILE_UNSUPPORTED",
            0,
        ),
        max_unknown_display_issues: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNKNOWN_DISPLAY_ISSUES",
            0,
        ),
        max_display_contract_refreshes: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_CONTRACT_REFRESHES",
            u64::MAX,
        ),
        max_display_issue_refresh_correlations: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_ISSUE_REFRESH_CORRELATIONS",
            0,
        ),
        max_display_tone_map_headroom_changes: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_TONE_MAP_HEADROOM_CHANGES",
            0,
        ),
        max_available_surface_format_changes: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_AVAILABLE_SURFACE_FORMAT_CHANGES",
            0,
        ),
        max_format_color_space_changes: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_FORMAT_COLOR_SPACE_CHANGES",
            0,
        ),
        max_present_mode_changes: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_PRESENT_MODE_CHANGES", 0),
        max_alpha_mode_changes: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_ALPHA_MODE_CHANGES", 0),
        max_display_payload_blockers: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_PAYLOAD_BLOCKERS",
            0,
        ),
        max_color_rejections: env_u64("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_COLOR_REJECTIONS", 0),
        max_missing_runtime_reports: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_MISSING_RUNTIME_REPORTS",
            0,
        ),
        max_missing_stage_reports: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_MISSING_STAGE_REPORTS",
            0,
        ),
        max_ready_records_missing_preview_candidate_context: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_READY_RECORDS_MISSING_PREVIEW_CANDIDATE_CONTEXT",
            u64::MAX,
        ),
        max_preview_candidate_id_regressions: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_PREVIEW_CANDIDATE_ID_REGRESSIONS",
            u64::MAX,
        ),
    }
}

fn viewer_gpu_output_display_baseline_budget_from_env() -> ViewerGpuOutputBudget {
    ViewerGpuOutputBudget {
        max_display_contract_refreshes: env_u64(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_CONTRACT_REFRESHES",
            ViewerGpuOutputBudget::display_baseline().max_display_contract_refreshes,
        ),
        ..viewer_gpu_output_budget_from_env()
    }
}

fn viewer_gpu_output_budget_report_from_jsonl(
    scenario: &'static str,
    source_path: impl Into<String>,
    contents: &str,
    budget: &ViewerGpuOutputBudget,
) -> anyhow::Result<ViewerGpuOutputHealthSmokeReport> {
    let summary = evaluate_jsonl(contents, budget)?;
    let source_path = source_path.into();
    let report = build_health_report(summary, scenario, Some(source_path));
    Ok(ViewerGpuOutputHealthSmokeReport { scenario, report })
}

fn run_case<F>(
    case: &'static str,
    iterations: usize,
    threshold_ms: u128,
    mut f: F,
) -> anyhow::Result<PerfCaseReport>
where
    F: FnMut() -> anyhow::Result<()>,
{
    let mut samples_ms = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started_at = Instant::now();
        f()?;
        samples_ms.push(started_at.elapsed().as_millis());
    }

    let total_ms = samples_ms.iter().copied().sum::<u128>();
    let avg_ms = total_ms / cmp::max(iterations as u128, 1);
    let max_ms = samples_ms.iter().copied().max().unwrap_or(0);
    let passed = max_ms <= threshold_ms;

    Ok(PerfCaseReport {
        case,
        iterations,
        samples_ms,
        avg_ms,
        max_ms,
        threshold_ms,
        passed,
    })
}

#[test]
#[ignore = "development viewer GPU output budget smoke; run after capturing MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT JSONL"]
fn viewer_gpu_output_budget_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf smoke lock");
    let output_path = std::env::var_os("MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT")
        .map(PathBuf::from)
        .context(
            "MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT must point to a viewer GPU output JSONL file",
        )?;
    let contents = std::fs::read_to_string(&output_path).with_context(|| {
        format!(
            "failed to read viewer GPU output JSONL: {}",
            output_path.display()
        )
    })?;
    let budget = viewer_gpu_output_budget_from_env();
    let report = viewer_gpu_output_budget_report_from_jsonl(
        VIEWER_GPU_OUTPUT_BUDGET_SCENARIO,
        output_path.display().to_string(),
        &contents,
        &budget,
    )?;
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_VIEWER_GPU_OUTPUT_HEALTH_REPORT_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    if report.report.verdict == ViewerGpuOutputHealthVerdict::Fail {
        anyhow::bail!("viewer GPU output budget smoke failed: {report_json}");
    }
    Ok(())
}

#[test]
#[ignore = "development baseline viewer display smoke; run after capturing MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT JSONL"]
fn viewer_gpu_output_display_baseline_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf smoke lock");
    let output_path = std::env::var_os("MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT")
        .map(PathBuf::from)
        .context(
            "MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT must point to a viewer GPU output JSONL file",
        )?;
    let contents = std::fs::read_to_string(&output_path).with_context(|| {
        format!(
            "failed to read viewer GPU output JSONL: {}",
            output_path.display()
        )
    })?;
    let budget = viewer_gpu_output_display_baseline_budget_from_env();
    let report = viewer_gpu_output_budget_report_from_jsonl(
        VIEWER_GPU_OUTPUT_DISPLAY_BASELINE_SCENARIO,
        output_path.display().to_string(),
        &contents,
        &budget,
    )?;
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_VIEWER_GPU_OUTPUT_DISPLAY_BASELINE_HEALTH_REPORT_JSON={report_json}");
    write_report_if_needed(&report_json)?;
    if report.report.verdict == ViewerGpuOutputHealthVerdict::Fail {
        anyhow::bail!("viewer GPU output display baseline smoke failed: {report_json}");
    }
    Ok(())
}

#[test]
#[ignore = "development performance smoke test; run manually"]
fn perf_project_lifecycle_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");

    let create_threshold_ms = env_u128("MONDRIAN_PERF_CREATE_MS", 8_000);
    let open_threshold_ms = env_u128("MONDRIAN_PERF_OPEN_MS", 6_000);
    let save_threshold_ms = env_u128("MONDRIAN_PERF_SAVE_MS", 6_000);

    let open_iters = env_usize("MONDRIAN_PERF_OPEN_ITERS", 3);
    let save_iters = env_usize("MONDRIAN_PERF_SAVE_ITERS", 5);

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root = std::env::temp_dir().join(format!("mondrian_perf_smoke_{uniq}"));
    fs::create_dir_all(&root)?;

    let state = AppState::new();
    let (report, owner_closure) = run_with_perf_owners(
        state,
        Vec::<PreviewProductionRuntime<HeadlessViewerGpuOutput>>::new(),
        None,
        |state, _, _| -> anyhow::Result<Vec<PerfCaseReport>> {
            let project_path = root.join("perf-smoke.mdp");

            let create_case =
                run_case("project.create_new_project", 1, create_threshold_ms, || {
                    state.create_new_project_at(
                        project_path.clone(),
                        "perf-smoke",
                        1920,
                        1080,
                        Rational::FPS_25,
                    )
                })?;

            let open_case = run_case(
                "project.open_existing",
                open_iters,
                open_threshold_ms,
                || state.open_project_file(project_path.clone()),
            )?;

            let save_case = run_case(
                "project.save_existing",
                save_iters,
                save_threshold_ms,
                || state.save_project_file(),
            )?;

            Ok(vec![create_case, open_case, save_case])
        },
    )?;

    fs::remove_dir_all(&root).with_context(|| {
        format!(
            "remove closed Project performance fixture {}",
            root.display()
        )
    })?;

    let evidence = report
        .iter()
        .map(|case| ProjectPerfCaseEvidence { case, owner_closure: &owner_closure })
        .collect::<Vec<_>>();
    let report_json = serde_json::to_string(&evidence)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    let failed_cases: Vec<_> = report.iter().filter(|c| !c.passed).map(|c| c.case).collect();
    if !failed_cases.is_empty() {
        anyhow::bail!(
            "performance smoke test failed: {:?}; report: {}",
            failed_cases,
            report_json
        );
    }

    Ok(())
}

#[test]
#[ignore = "development app UI scale smoke test; run manually"]
fn app_ui_scale_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");

    let asset_count = env_usize_clamped("MONDRIAN_UI_PERF_ASSETS", 360, 32, 5_000);
    let clip_count = env_usize_clamped("MONDRIAN_UI_PERF_CLIPS", 720, 24, 10_000);
    let effect_count = env_usize_clamped("MONDRIAN_UI_PERF_EFFECTS", 480, 0, 20_000);
    let resize_iterations = env_usize_clamped("MONDRIAN_UI_PERF_RESIZE_ITERS", 40, 4, 500);
    let playback_frames = env_usize_clamped("MONDRIAN_UI_PERF_PLAYBACK_FRAMES", 120, 8, 2_000);
    let refresh_iterations = env_usize_clamped("MONDRIAN_UI_PERF_REFRESH_ITERS", 8, 1, 100);

    let build_threshold_ms = env_u128("MONDRIAN_UI_PERF_BUILD_MS", 10_000);
    let refresh_threshold_ms = env_u128("MONDRIAN_UI_PERF_REFRESH_MS", 2_500);
    let resize_threshold_ms = env_u128("MONDRIAN_UI_PERF_RESIZE_MS", 1_500);
    let paint_threshold_ms = env_u128("MONDRIAN_UI_PERF_PAINT_MS", 1_500);
    let playback_threshold_ms = env_u128("MONDRIAN_UI_PERF_PLAYBACK_MS", 8_000);
    let preview_probe_threshold_ms = env_u128("MONDRIAN_UI_PERF_PREVIEW_PROBE_MS", 1_500);
    let preview_playback_threshold_ms = env_u128("MONDRIAN_UI_PERF_PREVIEW_PLAYBACK_MS", 4_000);

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_ui_perf_smoke_{uniq}"));
    fs::create_dir_all(&root_dir)?;

    let state = build_app_ui_perf_state(&root_dir, asset_count, clip_count, effect_count)?;
    let preview_service = WindowPreviewAdapter::new();
    let preview_playback_service = WindowPreviewAdapter::new();
    // This headless UI probe has no Window GPU registration authority. Drive
    // the production bounded CPU fallback explicitly so it qualifies a real
    // Program Output/color boundary instead of stopping at GpuComposite.
    preview_service.request_viewer_cpu_fallback("headless App UI performance probe");
    preview_playback_service.request_viewer_cpu_fallback("headless App UI performance probe");
    let (mut report, owner_closure) = run_with_perf_owners(
        state,
        vec![preview_service, preview_playback_service],
        None,
        |state, previews, _| -> anyhow::Result<AppUiScaleReport> {
            let preview_service =
                previews.first().context("app UI scale omitted its Preview diagnostics owner")?;
            let preview_playback_service =
                previews.get(1).context("app UI scale omitted its playback Preview owner")?;
            install_perf_timeline_render_cache(preview_service, &root_dir.join("preview-cache"))?;
            install_perf_timeline_render_cache(
                preview_playback_service,
                &root_dir.join("playback-preview-cache"),
            )?;
            let bounds = Rect::new(0.0, 0.0, 1920.0, 1080.0);
            let theme = ThemePreset::Dark.build();

            let build_case = run_case(
                "app_ui.root_build_large_project",
                1,
                build_threshold_ms,
                || {
                    let mut root = AppUiAppRoot::from_app_state(state);
                    TreeWalker::layout(&mut root, bounds);
                    Ok(())
                },
            )?;

            let mut root = AppUiAppRoot::from_app_state(state);
            TreeWalker::layout(&mut root, bounds);

            let refresh_case = run_case(
                "app_ui.refresh_large_project",
                refresh_iterations,
                refresh_threshold_ms,
                || {
                    root.refresh_from_app_state(state);
                    TreeWalker::layout(&mut root, bounds);
                    Ok(())
                },
            )?;

            let resize_case = run_case("app_ui.resize_loop", 1, resize_threshold_ms, || {
                for index in 0..resize_iterations {
                    let width = 1280.0 + (index % 9) as f32 * 83.0;
                    let height = 720.0 + (index % 7) as f32 * 47.0;
                    TreeWalker::layout(&mut root, Rect::new(0.0, 0.0, width, height));
                }
                TreeWalker::layout(&mut root, bounds);
                Ok(())
            })?;

            let mut initial_paint_commands = 0usize;
            let paint_case = run_case("app_ui.paint_large_project", 1, paint_threshold_ms, || {
                initial_paint_commands = paint_command_count(&root, &theme, bounds);
                anyhow::ensure!(
                    initial_paint_commands > 0,
                    "app UI root emitted no paint commands"
                );
                Ok(())
            })?;

            state.play()?;
            let mut playback_paint_commands_max = 0usize;
            let playback_case = run_case(
                "app_ui.sustained_playback_refresh",
                1,
                playback_threshold_ms,
                || {
                    for frame in 0..playback_frames {
                        state.set_playback_frame_running(frame as i64);
                        root.refresh_playback_frame_from_app_state(state, None);
                        TreeWalker::layout(&mut root, bounds);
                        if frame % 12 == 0 {
                            playback_paint_commands_max = playback_paint_commands_max
                                .max(paint_command_count(&root, &theme, bounds));
                        }
                    }
                    Ok(())
                },
            )?;
            state.pause()?;

            let mut preview_diagnostics = preview_service.diagnostics();
            let preview_probe_case = run_case(
                "app_ui.preview_diagnostics_probe",
                1,
                preview_probe_threshold_ms,
                || {
                    wait_for_window_preview_color_evidence(
                        preview_service,
                        state,
                        Duration::from_millis(
                            preview_probe_threshold_ms.min(u128::from(u64::MAX)) as u64
                        ),
                    )?;
                    preview_diagnostics = preview_service.diagnostics();
                    Ok(())
                },
            )?;

            let mut preview_playback_diagnostics = preview_playback_service.diagnostics();
            let preview_playback_case = run_case(
                "app_ui.preview_playback_refresh",
                1,
                preview_playback_threshold_ms,
                || {
                    for frame in 0..playback_frames {
                        state.set_playback_frame_running(frame as i64);
                        root.refresh_playback_frame_from_app_state(
                            state,
                            Some(preview_playback_service),
                        );
                        TreeWalker::layout(&mut root, bounds);
                    }
                    wait_for_window_preview_color_evidence(
                        preview_playback_service,
                        state,
                        Duration::from_millis(
                            preview_playback_threshold_ms.min(u128::from(u64::MAX)) as u64,
                        ),
                    )?;
                    preview_playback_diagnostics = preview_playback_service.diagnostics();
                    Ok(())
                },
            )?;
            state.pause()?;

            Ok(AppUiScaleReport {
                scenario: "app_ui_scale",
                assets: asset_count,
                clips: clip_count,
                effects: effect_count,
                resize_iterations,
                playback_frames,
                initial_paint_commands,
                playback_paint_commands_max,
                preview_diagnostics,
                preview_color_report: build_preview_color_health_report(
                    preview_diagnostics.color_health_summary(),
                    "app_ui_scale_preview",
                ),
                preview_playback_diagnostics,
                preview_playback_color_report: build_preview_color_health_report(
                    preview_playback_diagnostics.color_health_summary(),
                    "app_ui_scale_preview_playback",
                ),
                owner_closure: None,
                cases: vec![
                    build_case,
                    refresh_case,
                    resize_case,
                    paint_case,
                    playback_case,
                    preview_probe_case,
                    preview_playback_case,
                ],
            })
        },
    )?;
    report.owner_closure = Some(owner_closure);

    fs::remove_dir_all(&root_dir).with_context(|| {
        format!(
            "remove closed app UI performance fixture {}",
            root_dir.display()
        )
    })?;

    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    report
        .owner_closure
        .as_ref()
        .context("app UI scale report omitted exact owner-closure evidence")?
        .validate()?;

    let failed_color_gates = app_ui_scale_color_gate_failures(
        &report.preview_color_report,
        &report.preview_playback_color_report,
    );
    if !failed_color_gates.is_empty() {
        anyhow::bail!(
            "app UI scale color-health gate failed: {:?}; report: {}",
            failed_color_gates,
            report_json
        );
    }

    anyhow::ensure!(
        report.preview_playback_diagnostics.unavailability.stages.timeline_evaluation == 0,
        "app UI scale success fixture produced TimelineEvaluation blockers; report: {}",
        report_json
    );
    let visual_cache = report.preview_playback_diagnostics.visual_program_cache;
    anyhow::ensure!(
        visual_cache.author_fingerprint_evaluations == 1
            && visual_cache.author_snapshot_binding_misses == 1
            && visual_cache.rejected_residency == 0,
        "app UI scale Preview did not retain one exact author-generation visual binding: {:?}; report: {}",
        visual_cache,
        report_json
    );

    let failed_cases: Vec<_> =
        report.cases.iter().filter(|case| !case.passed).map(|case| case.case).collect();
    if !failed_cases.is_empty() {
        anyhow::bail!(
            "app UI scale smoke test failed: {:?}; report: {}",
            failed_cases,
            report_json
        );
    }

    Ok(())
}

fn wait_for_window_preview_color_evidence(
    preview: &WindowPreviewAdapter,
    state: &AppState,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        // CPU fallback is deliberately scheduled through the same candidate
        // seam used by the Window GPU path. Presentation itself is a pure
        // projection and cannot start or drain asynchronous execution.
        let _ = preview.gpu_preview_frame(state.preview_frame_execution_request(Instant::now()));
        let _ = preview.poll_playback_work(
            state.pending_playback_frame_demand_identity(),
            state.preview_transport_intent(),
        );
        let _ = preview.viewer_preview_for_state(state);
        if preview.diagnostics().color_health_summary().is_some() {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "headless Window Preview did not produce bounded CPU-fallback color evidence"
        );
        thread::yield_now();
    }
}

#[test]
#[ignore = "development preview media decode/cache smoke test; run manually"]
fn preview_media_decode_cache_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");

    let frame_count = env_usize_clamped("MONDRIAN_PREVIEW_MEDIA_FRAMES", 12, 3, 120);
    let cache_iterations = env_usize_clamped("MONDRIAN_PREVIEW_MEDIA_CACHE_ITERS", 30, 1, 500);
    let first_frame_threshold_ms = env_u128("MONDRIAN_PREVIEW_MEDIA_FIRST_READY_MS", 10_000);
    let cache_threshold_ms = env_u128("MONDRIAN_PREVIEW_MEDIA_CACHE_REFRESH_MS", 1_000);
    let gpu_candidate_threshold_ms = env_u128("MONDRIAN_PREVIEW_MEDIA_GPU_CANDIDATE_MS", 1_000);
    let sequential_threshold_ms = env_u128("MONDRIAN_PREVIEW_MEDIA_SEQUENCE_READY_MS", 8_000);
    let scrub_threshold_ms = env_u128("MONDRIAN_PREVIEW_MEDIA_SCRUB_READY_MS", 8_000);
    let ready_timeout =
        Duration::from_millis(env_u128("MONDRIAN_PREVIEW_MEDIA_READY_TIMEOUT_MS", 10_000) as u64);

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_preview_media_perf_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let video_path = root_dir.join("preview-media-smoke.mp4");

    if !generate_preview_media_fixture(&video_path)? {
        let report_json = serde_json::json!({
            "scenario": "preview_media_decode_cache",
            "skipped": "ffmpeg CLI unavailable or fixture generation failed",
            "eligible": false,
        })
        .to_string();
        eprintln!("MONDRIAN_PERF_JSON={report_json}");
        write_report_if_needed(&report_json)?;
        fs::remove_dir_all(&root_dir).with_context(|| {
            format!(
                "remove ineligible Preview performance fixture {}",
                root_dir.display()
            )
        })?;
        anyhow::bail!("Preview performance fixture generation is required: {report_json}");
    }

    let result = run_preview_media_access_mode_probe(
        &root_dir,
        &video_path,
        "preview_media_decode_cache",
        frame_count,
        cache_iterations,
        first_frame_threshold_ms,
        cache_threshold_ms,
        gpu_candidate_threshold_ms,
        sequential_threshold_ms,
        scrub_threshold_ms,
        ready_timeout,
        None,
    );

    fs::remove_dir_all(&root_dir).with_context(|| {
        format!(
            "remove closed Preview performance fixture {}",
            root_dir.display()
        )
    })?;

    let report = result?;
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    validate_preview_media_access_mode_report(&report, &report_json)?;

    Ok(())
}

fn run_preview_media_access_mode_probe(
    root_dir: &Path,
    video_path: &Path,
    scenario: &'static str,
    frame_count: usize,
    cache_iterations: usize,
    first_frame_threshold_ms: u128,
    cache_threshold_ms: u128,
    gpu_candidate_threshold_ms: u128,
    sequential_threshold_ms: u128,
    scrub_threshold_ms: u128,
    ready_timeout: Duration,
    overall_deadline: Option<Instant>,
) -> anyhow::Result<PreviewMediaPerfReport> {
    run_preview_media_access_mode_probe_with_media_info(
        root_dir,
        video_path,
        None,
        scenario,
        frame_count,
        cache_iterations,
        first_frame_threshold_ms,
        cache_threshold_ms,
        gpu_candidate_threshold_ms,
        sequential_threshold_ms,
        scrub_threshold_ms,
        ready_timeout,
        overall_deadline,
    )
}

fn run_preview_media_access_mode_probe_with_media_info(
    root_dir: &Path,
    video_path: &Path,
    media_info: Option<MediaInfo>,
    scenario: &'static str,
    frame_count: usize,
    cache_iterations: usize,
    first_frame_threshold_ms: u128,
    cache_threshold_ms: u128,
    gpu_candidate_threshold_ms: u128,
    sequential_threshold_ms: u128,
    scrub_threshold_ms: u128,
    ready_timeout: Duration,
    overall_deadline: Option<Instant>,
) -> anyhow::Result<PreviewMediaPerfReport> {
    ensure_preview_media_access_mode_deadline(overall_deadline, scenario, None)?;
    anyhow::ensure!(
        frame_count >= 3,
        "preview access-mode probe requires at least three frames to prove a cold Session followed by a real reused backward seek"
    );
    // Scrub and still-frame phases deliberately use disjoint timeline ranges.
    // Otherwise the Frame Store can satisfy the second phase and falsely claim
    // access-mode coverage without exercising its media Session.
    // Reserve two frames outside the interactive scrub/still windows for the
    // persistent-cache proof. Reusing an interactive frame can legitimately
    // be satisfied by a retained prepared/terminal GPU candidate, which means
    // no new disk lookup is owned by the cache probe.
    let persistent_cache_frame = frame_count.saturating_mul(2);
    let persistent_cache_release_frame = persistent_cache_frame.saturating_add(1);
    let sequence_frame_count = persistent_cache_release_frame.saturating_add(1).max(2);
    let state = match media_info {
        Some(media_info) => build_preview_media_perf_state_with_media_info(
            root_dir,
            video_path,
            Some(media_info),
            sequence_frame_count,
        )?,
        None => build_preview_media_perf_state(root_dir, video_path, sequence_frame_count)?,
    };
    let (state, preview_service) = create_perf_preview(state)?;
    let (mut report, owner_closure) = run_with_perf_gpu_factory(
        state,
        vec![preview_service],
        HeadlessViewerGpuAdapter::new,
        |state, previews, gpu_adapter| -> anyhow::Result<PreviewMediaPerfReport> {
            let preview_service = previews
                .first()
                .context("preview access-mode probe omitted its Preview owner")?;
            let gpu_adapter =
                gpu_adapter.context("preview access-mode probe omitted its GPU owner")?;
            install_perf_timeline_render_cache(
                preview_service,
                &root_dir.join("timeline-render-cache"),
            )?;
            configure_headless_gpu_decode_admission(preview_service, gpu_adapter)?;
            let mut headless_gpu = HeadlessViewerGpuExecutionSummary {
                adapter: Some(gpu_adapter.adapter_info().clone()),
                ..HeadlessViewerGpuExecutionSummary::default()
            };
            ensure_preview_media_access_mode_deadline(
                overall_deadline,
                scenario,
                Some(preview_service),
            )?;

            let first_frame_case = run_case(
                "preview_media.first_frame_ready",
                1,
                first_frame_threshold_ms,
                || {
                    state.seek(0)?;
                    wait_for_headless_gpu_ready(
                        preview_service,
                        state,
                        gpu_adapter,
                        &mut headless_gpu,
                        ready_timeout,
                    )
                },
            )?;

            let cached_frame_case = run_case(
                "preview_media.cached_frame_refresh",
                1,
                cache_threshold_ms,
                || {
                    for _ in 0..cache_iterations {
                        // A cache lookup may concurrently schedule fresher media work.
                        // The retained frame is deliberately reported as Stale while
                        // that replacement is pending, so keep it visible and wait for
                        // the exact requested frame instead of treating Stale as a
                        // render failure.
                        ensure_preview_media_access_mode_deadline(
                            overall_deadline,
                            scenario,
                            Some(preview_service),
                        )?;
                        wait_for_headless_gpu_ready(
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut headless_gpu,
                            ready_timeout,
                        )?;
                    }
                    Ok(())
                },
            )?;

            let scrub_case = run_case(
                "preview_media.active_scrub_and_settled_ready_window",
                1,
                scrub_threshold_ms,
                || {
                    for sample in 0..frame_count {
                        let frame = session_warm_then_backward_seek_frame(sample, frame_count);
                        state.seek_with_source(frame as i64, TimelineSeekSource::PointerDrag)?;
                        ensure_preview_media_access_mode_deadline(
                            overall_deadline,
                            scenario,
                            Some(preview_service),
                        )?;
                        wait_for_headless_scrub_then_settle(
                            frame as i64,
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut headless_gpu,
                            ready_timeout,
                        )?;
                    }
                    state.seek(frame_count.saturating_sub(1) as i64)?;
                    Ok(())
                },
            )?;

            let still_case = run_case(
                "preview_media.random_access_still_ready_window",
                1,
                sequential_threshold_ms,
                || {
                    for sample in 0..frame_count {
                        let frame = frame_count.saturating_add(
                            session_warm_then_backward_seek_frame(sample, frame_count),
                        );
                        state.seek(frame as i64)?;
                        ensure_preview_media_access_mode_deadline(
                            overall_deadline,
                            scenario,
                            Some(preview_service),
                        )?;
                        wait_for_headless_gpu_ready(
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut headless_gpu,
                            ready_timeout,
                        )?;
                    }
                    Ok(())
                },
            )?;

            // The persistent-cache probe deliberately requests a CPU-addressable
            // output. Capture interactive performance before that functional
            // probe so its intentional 4K materialization cannot be attributed
            // to RandomAccessStillFrame GPU steady-state work.
            let performance_diagnostics = preview_service.diagnostics();
            let persistent_cache_case = run_case(
                "preview_media.persistent_cache_verified_hit",
                1,
                cache_threshold_ms.saturating_mul(4),
                || {
                    // Persistent working-frame artifacts are produced by the
                    // bounded CPU Viewer fallback. A GPU-only presentation
                    // has no CPU working frame to publish and must not be
                    // mistaken for cache evidence.
                    preview_service.request_viewer_cpu_fallback(
                        "performance Timeline render-cache publication probe",
                    );
                    state.seek(persistent_cache_frame as i64)?;
                    let publication_deadline = Instant::now() + ready_timeout;
                    let publications_before =
                        preview_service.diagnostics().timeline_render_cache.publications;
                    while preview_service.diagnostics().timeline_render_cache.publications
                        <= publications_before
                    {
                        let _ = preview_service.gpu_preview_frame(
                            state.preview_frame_execution_request(Instant::now()),
                        );
                        let _ = pump_playback_preview(state, preview_service);
                        anyhow::ensure!(
                            Instant::now() < publication_deadline,
                            "Timeline render cache did not durably publish the first Preview frame"
                        );
                        thread::yield_now();
                    }
                    anyhow::ensure!(
                        preview_service.diagnostics().timeline_render_cache.publications
                            > publications_before,
                        "Timeline render cache publication was not owned by this probe"
                    );
                    preview_service.clear_viewer_cpu_fallback();
                    state.seek(persistent_cache_release_frame as i64)?;
                    wait_for_headless_gpu_ready(
                        preview_service,
                        state,
                        gpu_adapter,
                        &mut headless_gpu,
                        ready_timeout,
                    )?;
                    let cache_settle_deadline = Instant::now() + ready_timeout;
                    loop {
                        let cache = preview_service.diagnostics().timeline_render_cache;
                        let completed_lookups = cache
                            .hits
                            .saturating_add(cache.misses)
                            .saturating_add(cache.corruptions);
                        if cache.lookup_submissions == completed_lookups
                            && cache.publication_submissions == cache.publications
                        {
                            break;
                        }
                        anyhow::ensure!(
                            cache.failures == 0 && cache.dropped_results == 0,
                            "Timeline render cache failed while settling pre-baseline work: {cache:?}"
                        );
                        let _ = pump_playback_preview(state, preview_service);
                        anyhow::ensure!(
                            Instant::now() < cache_settle_deadline,
                            "Timeline render cache did not settle pre-baseline work: {cache:?}"
                        );
                        thread::yield_now();
                    }
                    // Establish a genuinely cold presentation boundary. The
                    // Runtime reset alone cannot revoke the Headless Adapter's
                    // queue-ordered/current physical outputs; either can be
                    // promoted back into the Runtime and satisfy the demand
                    // without owning a new persistent-cache lookup.
                    drain_headless_gpu_submission(
                        preview_service,
                        state,
                        gpu_adapter,
                        &mut headless_gpu,
                        ready_timeout,
                    )?;
                    gpu_adapter
                        .retain_staged_successor_intents(&[])
                        .context("retire persistent-cache probe GPU staging")?;
                    preview_service.clear_memory_residency_for_persistent_cache_test();
                    gpu_adapter.clear_physical_outputs();
                    let cache_before = preview_service.diagnostics().timeline_render_cache;
                    // Bind the execution policy before publishing the new
                    // demand. Reversing these operations allows a retained GPU
                    // candidate to satisfy the seek before the CPU-addressable
                    // cache probe owns an identity.
                    preview_service.request_viewer_cpu_fallback(
                        "performance Timeline render-cache verified-hit probe",
                    );
                    state.seek(persistent_cache_frame as i64)?;
                    let hit_deadline = Instant::now() + ready_timeout;
                    while !persistent_cache_request_verified(
                        cache_before,
                        preview_service.diagnostics().timeline_render_cache,
                    ) {
                        let _ = preview_service.gpu_preview_frame(
                            state.preview_frame_execution_request(Instant::now()),
                        );
                        let _ = pump_playback_preview(state, preview_service);
                        anyhow::ensure!(
                            Instant::now() < hit_deadline,
                            "Timeline render cache did not return a verified hit after memory reset; before={cache_before:?}, current={:?}",
                            preview_service.diagnostics().timeline_render_cache,
                        );
                        thread::yield_now();
                    }
                    preview_service.clear_viewer_cpu_fallback();
                    Ok(())
                },
            )?;

            let gpu_candidate_case = run_case(
                "preview_media.gpu_candidate_ready",
                1,
                gpu_candidate_threshold_ms,
                || {
                    wait_for_headless_gpu_ready(
                        preview_service,
                        state,
                        gpu_adapter,
                        &mut headless_gpu,
                        ready_timeout,
                    )
                },
            )?;
            settle_headless_preview_and_release_transport_media(
                preview_service,
                state,
                gpu_adapter,
                &mut headless_gpu,
                ready_timeout,
            )?;
            let gpu_timings = gpu_adapter
                .finish_gpu_timings()
                .context("finish deferred headless Viewer GPU timestamp maps")?;
            headless_gpu.record_gpu_timings(&gpu_timings);
            headless_gpu.discarded_gpu_timestamp_frames = gpu_adapter.discarded_gpu_timings();

            let preview_diagnostics = preview_service.diagnostics();
            let media_color_issues = summarize_active_sequence_media_color_issues(state)?;
            let preview_color_report = build_preview_color_health_report(
                preview_diagnostics.color_health_summary(),
                scenario,
            );
            let preview_decode_report =
                build_preview_decode_performance_report_with_required_access_modes(
                    performance_diagnostics
                        .decode_performance_summary(PREVIEW_DECODE_DEFAULT_SLOW_FRAME_BUDGET_US),
                    scenario,
                    PREVIEW_DECODE_DEFAULT_SLOW_FRAME_BUDGET_US,
                    &[
                        PreviewDecodeAccessMode::ScrubCursor,
                        PreviewDecodeAccessMode::RandomAccessStillFrame,
                    ],
                );
            let preview_render_report = performance_diagnostics
                .render_performance_summary(PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US)
                .map(|summary| {
                    build_preview_render_performance_report(
                        Some(summary),
                        scenario,
                        PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US,
                    )
                });
            let decode_failure_codes = preview_decode_hard_failures(&preview_decode_report);
            let render_failure_codes = preview_render_report
                .as_ref()
                .map(preview_render_hard_failures)
                .unwrap_or_default();
            Ok(PreviewMediaPerfReport {
                scenario,
                frames: frame_count,
                cache_iterations,
                headless_gpu,
                media_color_issues,
                preview_diagnostics,
                preview_color_report,
                decode_failure_codes,
                render_failure_codes,
                preview_decode_report,
                preview_render_report,
                owner_closure: None,
                cases: vec![
                    first_frame_case,
                    cached_frame_case,
                    persistent_cache_case,
                    scrub_case,
                    still_case,
                    gpu_candidate_case,
                ],
            })
        },
    )?;
    report.owner_closure = Some(owner_closure);
    Ok(report)
}

fn session_warm_then_backward_seek_frame(sample: usize, frame_count: usize) -> usize {
    match sample {
        0 => frame_count.saturating_sub(1),
        1 => 1,
        2 => 0,
        _ => sample.saturating_sub(1),
    }
}

#[test]
fn access_mode_probe_warms_then_forces_a_real_backward_seek() {
    assert_eq!(
        (0..6)
            .map(|sample| session_warm_then_backward_seek_frame(sample, 6))
            .collect::<Vec<_>>(),
        vec![5, 1, 0, 2, 3, 4]
    );
}

fn ensure_preview_media_access_mode_deadline(
    overall_deadline: Option<Instant>,
    scenario: &str,
    preview_service: Option<&HeadlessPreviewRuntime>,
) -> anyhow::Result<()> {
    if overall_deadline.is_some_and(|deadline| Instant::now() > deadline) {
        if let Some(preview_service) = preview_service {
            anyhow::bail!(
                "preview access-mode probe exceeded total timeout in scenario {scenario}; diagnostics: {:?}",
                preview_service.diagnostics()
            );
        }
        anyhow::bail!(
            "preview access-mode probe exceeded total timeout in scenario {scenario} before preview diagnostics were available"
        );
    }
    Ok(())
}

fn validate_preview_media_access_mode_report(
    report: &PreviewMediaPerfReport,
    report_json: &str,
) -> anyhow::Result<()> {
    report
        .owner_closure
        .as_ref()
        .context("preview media report omitted exact owner-closure evidence")?
        .validate()?;
    let cache = report.preview_diagnostics.timeline_render_cache;
    anyhow::ensure!(
        cache.lookup_submissions > 0
            && cache.publication_submissions > 0
            && cache.hits > 0
            && cache.misses > 0
            && cache.publications > 0,
        "preview media persistent Timeline render cache did not prove miss -> publication -> verified hit: {cache:?}; report: {report_json}"
    );
    anyhow::ensure!(
        cache.failures == 0 && cache.corruptions == 0 && cache.dropped_results == 0,
        "preview media persistent Timeline render cache reported a failed, corrupt, or dropped operation: {cache:?}; report: {report_json}"
    );
    let failed_cases: Vec<_> =
        report.cases.iter().filter(|case| !case.passed).map(|case| case.case).collect();
    if !failed_cases.is_empty() {
        anyhow::bail!(
            "preview media performance smoke test failed: {:?}; report: {}",
            failed_cases,
            report_json
        );
    }
    if report.preview_color_report.verdict == PreviewColorHealthVerdict::Fail {
        anyhow::bail!("preview media color report failed: {report_json}");
    }
    let access_mode_coverage_failures =
        preview_decode_required_access_mode_failures(&report.preview_decode_report);
    if !access_mode_coverage_failures.is_empty() {
        anyhow::bail!(
            "preview media decode access-mode coverage failed: {:?}; report: {}",
            access_mode_coverage_failures,
            report_json
        );
    }
    if !report.decode_failure_codes.is_empty() {
        anyhow::bail!(
            "preview media decode report failed: {:?}; report: {}",
            report.decode_failure_codes,
            report_json
        );
    }
    if !report.render_failure_codes.is_empty() {
        anyhow::bail!(
            "preview media render report failed: {:?}; report: {}",
            report.render_failure_codes,
            report_json
        );
    }
    if report.headless_gpu.rendered_frames == 0
        || report.headless_gpu.gpu_completion_observed_frames == 0
    {
        anyhow::bail!(
            "preview media gate produced no completed production Headless GPU execution; report: {}",
            report_json
        );
    }
    if report.headless_gpu.stage_diagnostics.readback_stages != 0
        || report.headless_gpu.stage_diagnostics.gpu_blockers != 0
        || report.headless_gpu.fallback_count != 0
    {
        anyhow::bail!(
            "preview media Headless GPU execution used a blocker, fallback, or readback path; report: {}",
            report_json
        );
    }
    let queue_wait_failures = preview_decode_access_mode_queue_wait_failures(
        &report.preview_decode_report,
        &[
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        ],
    );
    if !queue_wait_failures.is_empty() {
        anyhow::bail!(
            "preview media interactive decode queue wait failed: {:?}; report: {}",
            queue_wait_failures,
            report_json
        );
    }
    Ok(())
}

#[test]
#[ignore = "development preview media access-mode smoke for a real external media file; run manually"]
fn preview_media_external_access_mode_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");

    let Some(video_path) =
        std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_PATH").map(std::path::PathBuf::from)
    else {
        eprintln!(
            "MONDRIAN_PERF_JSON={{\"scenario\":\"preview_media_external_access_mode\",\"skipped\":\"MONDRIAN_PREVIEW_EXTERNAL_MEDIA_PATH not set\"}}"
        );
        return Ok(());
    };
    anyhow::ensure!(
        video_path.exists(),
        "MONDRIAN_PREVIEW_EXTERNAL_MEDIA_PATH does not exist: {}",
        video_path.display()
    );

    let frame_count = env_usize_clamped("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_FRAMES", 24, 3, 300);
    let cache_iterations =
        env_usize_clamped("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_CACHE_ITERS", 6, 1, 120);
    let first_frame_threshold_ms =
        env_u128("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_FIRST_READY_MS", 30_000);
    let cache_threshold_ms = env_u128("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_CACHE_REFRESH_MS", 2_000);
    let gpu_candidate_threshold_ms =
        env_u128("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_GPU_CANDIDATE_MS", 2_000);
    let sequential_threshold_ms =
        env_u128("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_SEQUENCE_READY_MS", 30_000);
    let scrub_threshold_ms = env_u128("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_SCRUB_READY_MS", 30_000);
    let ready_timeout = Duration::from_millis(env_u128(
        "MONDRIAN_PREVIEW_EXTERNAL_MEDIA_READY_TIMEOUT_MS",
        30_000,
    ) as u64);
    let overall_timeout = Duration::from_millis(env_u128(
        "MONDRIAN_PREVIEW_EXTERNAL_MEDIA_TOTAL_TIMEOUT_MS",
        120_000,
    ) as u64);

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_preview_external_media_{uniq}"));
    fs::create_dir_all(&root_dir)?;

    let overall_deadline = Instant::now() + overall_timeout;
    let media_info = probe_external_preview_media_info(&video_path)?;

    let result = run_preview_media_access_mode_probe_with_media_info(
        &root_dir,
        &video_path,
        Some(media_info),
        "preview_media_external_access_mode",
        frame_count,
        cache_iterations,
        first_frame_threshold_ms,
        cache_threshold_ms,
        gpu_candidate_threshold_ms,
        sequential_threshold_ms,
        scrub_threshold_ms,
        ready_timeout,
        Some(overall_deadline),
    );
    fs::remove_dir_all(&root_dir).with_context(|| {
        format!(
            "remove closed external Preview fixture {}",
            root_dir.display()
        )
    })?;

    let report = result?;
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;
    validate_preview_media_access_mode_report(&report, &report_json)?;

    Ok(())
}

#[test]
#[ignore = "development preview media continuous playback smoke test; run manually"]
fn preview_media_continuous_playback_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");

    let frame_count = env_usize_clamped("MONDRIAN_PREVIEW_PLAYBACK_FRAMES", 60, 8, 60);
    let frame_interval_ns = (env_usize_clamped("MONDRIAN_PREVIEW_PLAYBACK_FRAME_MS", 33, 1, 250)
        as u64)
        .saturating_mul(1_000_000);
    let playback_threshold_ms = env_u128("MONDRIAN_PREVIEW_PLAYBACK_WINDOW_MS", 8_000);
    let gpu_candidate_threshold_ms = env_u128("MONDRIAN_PREVIEW_PLAYBACK_GPU_CANDIDATE_MS", 1_000);
    let ready_timeout = Duration::from_millis(env_u128(
        "MONDRIAN_PREVIEW_PLAYBACK_READY_TIMEOUT_MS",
        10_000,
    ) as u64);

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_preview_playback_perf_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let video_path = root_dir.join("preview-playback-smoke.mp4");
    let fixture_duration_secs = frame_count.saturating_add(2).saturating_add(29) / 30;

    // The cadence probe needs one authored successor after its final measured
    // interval. Generate matching source-media headroom as well; extending
    // only the Clip would turn legitimate lookahead into an EOF decode fault.
    if !generate_preview_media_fixture_with_size(
        &video_path,
        320,
        180,
        fixture_duration_secs as u32,
    )? {
        let report_json = serde_json::json!({
            "scenario": "preview_media_continuous_playback",
            "skipped": "ffmpeg CLI unavailable or fixture generation failed",
            "eligible": false,
        })
        .to_string();
        eprintln!("MONDRIAN_PERF_JSON={report_json}");
        write_report_if_needed(&report_json)?;
        fs::remove_dir_all(&root_dir).with_context(|| {
            format!(
                "remove ineligible continuous Preview fixture {}",
                root_dir.display()
            )
        })?;
        anyhow::bail!("continuous Preview fixture generation is required: {report_json}");
    }

    let result = run_preview_media_continuous_playback_probe(
        &root_dir,
        &video_path,
        None,
        PreviewMediaPlaybackProbeConfig {
            scenario: "preview_media_continuous_playback",
            frame_count,
            // The initial presentation precedes the measured cadence loop and
            // the final interval must still have one exact successor. Keep the
            // performance window away from the authored content boundary.
            sequence_frame_count: frame_count.saturating_add(2),
            frame_interval_ns,
            playback_threshold_ms,
            gpu_candidate_threshold_ms,
            decode_slow_frame_budget_us: PREVIEW_DECODE_DEFAULT_SLOW_FRAME_BUDGET_US,
            ready_timeout,
            seek_probe_count: 0,
            seek_threshold_per_settled_ms: 1_000,
            resume_probe_frames: 0,
            resize_probe_frames: 0,
            layers: PlaybackProbeLayers::Single,
            probe_cancellation_recovery: false,
            native_video_gpu_timing: PreviewNativeVideoGpuTimingPolicy::Disabled,
            absolute_deadline: None,
            authored_output: PreviewMediaAuthoredOutput::SequenceDefault,
            gpu_extent_requirement: PreviewGpuExtentRequirement::ProductionSelected,
        },
    );

    fs::remove_dir_all(&root_dir).with_context(|| {
        format!(
            "remove closed continuous Preview fixture {}",
            root_dir.display()
        )
    })?;

    let report = result?;
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    report
        .owner_closure
        .as_ref()
        .context("continuous Preview report omitted exact owner-closure evidence")?
        .validate()?;

    let failed_cases: Vec<_> =
        report.cases.iter().filter(|case| !case.passed).map(|case| case.case).collect();
    if !failed_cases.is_empty() {
        anyhow::bail!(
            "preview media continuous playback smoke test failed: {:?}; report: {}",
            failed_cases,
            report_json
        );
    }
    if report.preview_color_report.verdict == PreviewColorHealthVerdict::Fail {
        anyhow::bail!("preview media playback color report failed: {report_json}");
    }
    if !report.decode_failure_codes.is_empty() {
        anyhow::bail!(
            "preview media continuous playback decode report failed: {:?}; report: {}",
            report.decode_failure_codes,
            report_json
        );
    }
    if !report.render_failure_codes.is_empty() {
        anyhow::bail!(
            "preview media continuous playback render report failed: {:?}; report: {}",
            report.render_failure_codes,
            report_json
        );
    }

    Ok(())
}

#[test]
#[ignore = "development preview media continuous playback smoke for a real external media file; run manually"]
fn preview_media_external_continuous_playback_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let Some(video_path) = std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH")
        .or_else(|| std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_MEDIA_PATH"))
        .map(std::path::PathBuf::from)
    else {
        eprintln!(
            "MONDRIAN_PERF_JSON={{\"scenario\":\"preview_media_external_continuous_playback\",\"skipped\":\"MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH not set\"}}"
        );
        return Ok(());
    };
    run_external_continuous_playback_gate(
        video_path,
        ExternalPlaybackQualification::Development,
        PlaybackProbeLayers::Single,
    )
}

#[test]
#[ignore = "development Source-Full dual-video playback/composite smoke; run manually"]
fn preview_media_external_dual_video_playback_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let Some(video_path) = std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_DUAL_VIDEO_MEDIA_PATH")
        .or_else(|| std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH"))
        .map(std::path::PathBuf::from)
    else {
        eprintln!(
            "MONDRIAN_PERF_JSON={{\"scenario\":\"preview_media_external_dual_video_playback\",\"skipped\":\"MONDRIAN_PREVIEW_EXTERNAL_DUAL_VIDEO_MEDIA_PATH not set\"}}"
        );
        return Ok(());
    };
    run_external_continuous_playback_gate(
        video_path,
        ExternalPlaybackQualification::Development,
        PlaybackProbeLayers::Dual,
    )
}

#[test]
#[ignore = "external dual video with point and spatial effects; requires media and GPU"]
fn preview_media_external_dual_effects_playback_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let path = std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH")
        .map(PathBuf::from)
        .context("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH is required")?;
    run_external_continuous_playback_gate(
        path,
        ExternalPlaybackQualification::Development,
        PlaybackProbeLayers::DualWithEffects,
    )
}

#[test]
#[ignore = "two hours of continuous device-backed video preview; requires long source media"]
fn preview_media_external_two_hour_soak() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let path = std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH")
        .map(PathBuf::from)
        .context("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH is required")?;
    run_external_continuous_playback_gate(
        path,
        ExternalPlaybackQualification::DevelopmentSoak,
        PlaybackProbeLayers::Single,
    )
}

#[test]
#[ignore = "sealed realtime 4K60 Main10 dual-layer playback gate; requires generated media and GPU"]
fn preview_media_realtime_4k60_dual_video_gate() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let video_path = std::env::var_os("MONDRIAN_REALTIME_4K60_MEDIA_PATH")
        .map(std::path::PathBuf::from)
        .context(
            "MONDRIAN_REALTIME_4K60_MEDIA_PATH is required; the sealed realtime gate never skips",
        )?;
    run_external_continuous_playback_gate(
        video_path,
        ExternalPlaybackQualification::SealedRealtime4k60,
        PlaybackProbeLayers::Dual,
    )
}

#[test]
#[ignore = "development preview media resolution-scale decode stability smoke; run manually"]
fn preview_media_resolution_scale_decode_stability_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");

    let ready_timeout = Duration::from_millis(env_u128(
        "MONDRIAN_PREVIEW_RESOLUTION_SCALE_READY_TIMEOUT_MS",
        30_000,
    ) as u64);
    let seek_frames_per_scale =
        env_usize_clamped("MONDRIAN_PREVIEW_RESOLUTION_SCALE_SEEKS", 8, 2, 24);

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_preview_resolution_scale_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let video_path = root_dir.join("preview-resolution-scale-smoke.mp4");

    if !generate_preview_media_fixture_with_size(&video_path, 640, 360, 2)? {
        eprintln!(
            "MONDRIAN_PERF_JSON={{\"scenario\":\"preview_media_resolution_scale_decode_stability\",\"skipped\":\"ffmpeg CLI unavailable or fixture generation failed\"}}"
        );
        let _ = fs::remove_dir_all(&root_dir);
        return Ok(());
    }

    let result = run_preview_media_resolution_scale_decode_stability_probe(
        &root_dir,
        &video_path,
        seek_frames_per_scale,
        ready_timeout,
    );
    let _ = fs::remove_dir_all(&root_dir);

    let report = result?;
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    anyhow::ensure!(
        report.passed,
        "preview media resolution-scale decode stability smoke failed: {report_json}"
    );
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
struct PreviewMediaResolutionScalePhaseEvidence {
    resolution_scale: f32,
    output_width: u32,
    output_height: u32,
    presented_frames: usize,
    decode_decoded_frame_count: u64,
    decode_random_access_still_frames: u64,
    decode_seeked_frames: u64,
    decoded_frame_delta_from_warm: u64,
}

#[derive(Debug, Clone, Serialize)]
struct PreviewMediaResolutionScaleDecodeStabilityReport {
    scenario: &'static str,
    source_width: u32,
    source_height: u32,
    sequence_frame_count: usize,
    seek_frames_per_scale: usize,
    phases: Vec<PreviewMediaResolutionScalePhaseEvidence>,
    passed: bool,
}

/// Stage-2/3 regression probe for the DecodeRepresentation contract: with real
/// media, switching the authored preview resolution scale (output extent) must
/// only change the composition/render target. The decode identity and the
/// decoded-frame residency are source-representation state, so replaying the
/// same frames at 1.0 -> 0.5 -> 0.25 must not consume one more decoded frame.
fn run_preview_media_resolution_scale_decode_stability_probe(
    root_dir: &Path,
    video_path: &Path,
    seek_frames_per_scale: usize,
    ready_timeout: Duration,
) -> anyhow::Result<PreviewMediaResolutionScaleDecodeStabilityReport> {
    let media_info = probe_media_info(video_path)
        .with_context(|| format!("probe resolution-scale media {}", video_path.display()))?;
    let source_video = media_info
        .primary_video()
        .context("resolution-scale fixture has no primary video stream")?;
    let source_width = source_video.width;
    let source_height = source_video.height;
    let sequence_frame_count = source_video
        .total_frames
        .and_then(|frames| usize::try_from(frames).ok())
        .unwrap_or(60)
        .clamp(seek_frames_per_scale.saturating_add(2), 60);
    let state = build_preview_media_perf_state_with_media_info(
        root_dir,
        video_path,
        Some(media_info),
        sequence_frame_count,
    )?;
    let (state, preview_service) = create_perf_preview(state)?;
    let (report, _closure) = run_with_perf_gpu_factory(
        state,
        vec![preview_service],
        || {
            HeadlessViewerGpuAdapter::new_with_native_import_gpu_timing_policy_and_observation_capacity(
            PreviewNativeVideoGpuTimingPolicy::Disabled.renderer_policy(),
            0,
        )
        },
        |state, previews, gpu| {
            let preview_service = &previews[0];
            let gpu_adapter = gpu.context("created resolution-scale GPU owner")?;
            install_perf_timeline_render_cache(
                preview_service,
                &root_dir.join("resolution-scale-render-cache"),
            )?;
            configure_headless_gpu_decode_admission(preview_service, gpu_adapter)?;
            // This probe measures reusable CPU-addressable decoded-frame
            // residency. Native decoder surfaces are deliberately retired
            // after a settled still frame so they cannot pin the hardware
            // decoder pool. Keep the qualified renderer/device observation,
            // but select Auto decode so real GPU composition still consumes
            // the reusable CPU representation.
            let mut decode_admission =
                resolve_playback_hardware_decode_admission(&gpu_adapter.native_import_support());
            decode_admission.request = PreviewHardwareDecodeRequest::Auto;
            preview_service.set_playback_hardware_decode_admission(decode_admission);
            let mut gpu_summary = HeadlessViewerGpuExecutionSummary {
                adapter: Some(gpu_adapter.adapter_info().clone()),
                ..HeadlessViewerGpuExecutionSummary::default()
            };
            let sequence_id = state
                .active_sequence_id()
                .context("resolution-scale probe has no active Sequence")?;

            let scales = [1.0_f32, 0.5, 0.25];
            let target_span = sequence_frame_count.saturating_sub(1);
            let mut phases = Vec::with_capacity(scales.len());
            let mut warm_decoded_frames = None;

            state.seek(0)?;
            for scale in scales {
                state.commit_sequence_edit(sequence_id, "修改预览分辨率", |sequence| {
                    let mut settings = sequence.settings.clone();
                    settings.preview.resolution_scale = scale;
                    sequence.apply_settings(settings)
                })?;
                let output = crate::app::preview_quality::preview_execution_resolution(
                    state
                        .active_sequence()
                        .context("resolution-scale probe lost its active Sequence")?
                        .settings
                        .resolution,
                    scale,
                    mondrian_playback::PreviewResolutionScale::Full,
                );
                for index in 0..seek_frames_per_scale {
                    let target = index
                        .saturating_add(1)
                        .saturating_mul(target_span)
                        .checked_div(seek_frames_per_scale.saturating_add(1))
                        .unwrap_or(0);
                    let source = if index % 2 == 0 {
                        TimelineSeekSource::PointerDrag
                    } else {
                        TimelineSeekSource::Settled
                    };
                    state.seek_with_source(target as i64, source)?;
                    if source == TimelineSeekSource::PointerDrag {
                        wait_for_headless_scrub_then_settle(
                            target as i64,
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut gpu_summary,
                            ready_timeout,
                        )?;
                    } else {
                        wait_for_headless_gpu_ready(
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut gpu_summary,
                            ready_timeout,
                        )?;
                    }
                }
                wait_for_preview_work_quiescence(preview_service, state, ready_timeout)?;
                let diagnostics = preview_service.diagnostics();
                let decoded = diagnostics.decode_decoded_frame_count;
                let warm = *warm_decoded_frames.get_or_insert(decoded);
                phases.push(PreviewMediaResolutionScalePhaseEvidence {
                    resolution_scale: scale,
                    output_width: output.width,
                    output_height: output.height,
                    presented_frames: seek_frames_per_scale,
                    decode_decoded_frame_count: decoded,
                    decode_random_access_still_frames: diagnostics
                        .decode_random_access_still_frames,
                    decode_seeked_frames: diagnostics.decode_seeked_frames,
                    decoded_frame_delta_from_warm: decoded.saturating_sub(warm),
                });
            }

            let warm_decoded =
                warm_decoded_frames.context("resolution-scale probe recorded no warm phase")?;
            let extents_changed = phases.windows(2).all(|pair| {
                (pair[0].output_width, pair[0].output_height)
                    != (pair[1].output_width, pair[1].output_height)
            });
            let decode_stable =
                phases.iter().skip(1).all(|phase| phase.decoded_frame_delta_from_warm == 0);
            let passed = warm_decoded > 0 && extents_changed && decode_stable;
            Ok(PreviewMediaResolutionScaleDecodeStabilityReport {
                scenario: "preview_media_resolution_scale_decode_stability",
                source_width,
                source_height,
                sequence_frame_count,
                seek_frames_per_scale,
                phases,
                passed,
            })
        },
    )?;
    Ok(report)
}

#[test]
#[ignore = "manual bounded product-audio source smoke; requires real external media"]
fn audio_bounded_source_external_render_smoke() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let Some(media_path) =
        std::env::var_os("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH").map(std::path::PathBuf::from)
    else {
        eprintln!(
            "MONDRIAN_PERF_JSON={{\"scenario\":\"audio_bounded_source_external_render\",\"skipped\":\"MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH not set\"}}"
        );
        return Ok(());
    };
    let media_info = probe_media_info(&media_path)?;
    anyhow::ensure!(
        !media_info.audio_streams.is_empty(),
        "external bounded-audio smoke source has no audio stream"
    );
    anyhow::ensure!(
        media_info
            .primary_audio()
            .and_then(|stream| stream.duration)
            .is_some_and(|duration| duration.as_micros() >= 22_000_000),
        "external bounded-audio smoke requires at least 22 seconds of proven primary audio"
    );
    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_audio_source_smoke_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let result = (|| {
        let library = AssetLibrary::open(root_dir.join("library"))?;
        let asset_id = commit_perf_media_probe(&library, &media_path, media_info)?;
        let mut sequence = Sequence::new("Bounded audio source smoke");
        let duration = TimelineTime::new(22, 1)?;
        let track_id = sequence.audio_tracks[0].id;
        sequence.add_media_audio_clip(
            track_id,
            Clip::new(asset_id, TimelineTime::ZERO, duration)?,
            AudioSourceComponentId::primary(),
        )?;
        let cache = Arc::new(AudioSourceCache::new(48_000));
        let renderer = TimelineAudioPcmRenderer::new(
            sequence.clone(),
            vec![sequence],
            library,
            Arc::clone(&cache),
            AudioRuntimeResourceGrant::new(64, 768 * 1024 * 1024, 128 * 1024 * 1024),
            mondrian_audio::AudioAuditionOverlay::default(),
            48_000,
            AudioChannelLayout::Stereo,
        )?;
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        for (generation, start_sample) in
            [0, 24_000, 96_000, 480_000, 960_000].into_iter().enumerate()
        {
            let rendered = renderer.render(
                AudioPcmRenderRequest {
                    transport_activity: None,
                    loop_position: None,
                    start_sample,
                    frame_count: 2_048,
                    sample_rate: 48_000,
                    channel_layout: AudioChannelLayout::Stereo,
                    continuity: AudioPcmContinuity::Enter(AudioPcmRenderGeneration::new(
                        generation as u64 + 1,
                    )),
                },
                &cancellation,
            )?;
            let mondrian_media::AudioPcmRenderOutcome::Rendered(rendered) = rendered else {
                anyhow::bail!("audio source smoke did not produce PCM: {rendered:?}");
            };
            anyhow::ensure!(
                rendered.frame_count() == 2_048,
                "audio render extent shifted"
            );
            anyhow::ensure!(
                rendered.samples.iter().all(|sample| sample.is_finite()),
                "audio render produced non-finite PCM"
            );
        }
        let diagnostics = cache.diagnostics();
        anyhow::ensure!(
            diagnostics.entries == 3,
            "unexpected source residency: {diagnostics:?}"
        );
        anyhow::ensure!(
            diagnostics.reserved_bytes <= diagnostics.byte_budget,
            "audio source cache exceeded byte budget: {diagnostics:?}"
        );
        anyhow::ensure!(diagnostics.decode_successes == 3, "{diagnostics:?}");
        anyhow::ensure!(diagnostics.hits >= 2, "{diagnostics:?}");
        anyhow::ensure!(diagnostics.decoder_session_opens == 1, "{diagnostics:?}");
        anyhow::ensure!(
            diagnostics.decoder_sequential_reuses == 2,
            "{diagnostics:?}"
        );
        anyhow::ensure!(
            diagnostics.decoder_random_seek_restarts == 0,
            "{diagnostics:?}"
        );
        eprintln!(
            "MONDRIAN_PERF_JSON={}",
            serde_json::json!({
                "scenario": "audio_bounded_source_external_render",
                "entries": diagnostics.entries,
                "reserved_bytes": diagnostics.reserved_bytes,
                "byte_budget": diagnostics.byte_budget,
                "hits": diagnostics.hits,
                "misses": diagnostics.misses,
                "decode_successes": diagnostics.decode_successes,
                "decode_max_duration_us": diagnostics.decode_max_duration_us,
                "decoder_sessions": diagnostics.decoder_sessions,
                "decoder_session_capacity": diagnostics.decoder_session_capacity,
                "decoder_session_opens": diagnostics.decoder_session_opens,
                "decoder_sequential_reuses": diagnostics.decoder_sequential_reuses,
                "decoder_random_seek_restarts": diagnostics.decoder_random_seek_restarts,
                "decoder_cold_window_max_duration_us": diagnostics.decoder_cold_window_max_duration_us,
                "decoder_sequential_window_max_duration_us": diagnostics.decoder_sequential_window_max_duration_us,
                "evictions": diagnostics.evictions,
                "passed": true,
            })
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root_dir);
    result
}

#[test]
#[ignore = "development production CPAL + headless Viewer smoke; requires real external audio and an output device"]
fn playback_cpal_av_external_smoke() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry("app::perf_tests::playback_cpal_av_external_smoke")? {
        return Ok(());
    }
    let Some(media_path) =
        std::env::var_os("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH").map(PathBuf::from)
    else {
        eprintln!(
            "MONDRIAN_PERF_JSON={{\"scenario\":\"playback_cpal_av_external\",\"skipped\":\"MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH not set\"}}"
        );
        return Ok(());
    };
    run_cpal_av_external_smoke(
        media_path,
        "playback_cpal_av_external",
        CpalAvProbe::Smoke,
        None,
        |_, _| Ok(()),
        |state, realtime, gpu_summary, stream_generation| {
            #[cfg(feature = "validation")]
            {
                let initial_audio = state.audio_playback_snapshot();
                let requested_at = Instant::now();
                state.request_controlled_audio_output_recycle(stream_generation)?;
                let recovery = wait_for_production_av_recovery(
                    realtime,
                    state,
                    gpu_summary,
                    initial_audio,
                    requested_at,
                )?;
                anyhow::ensure!(
                    recovery.request_to_loss_us.is_some()
                        && recovery.request_to_synthetic_us.is_some()
                        && recovery.request_to_reopen_us.is_some()
                        && recovery.request_to_recovered_us.is_some(),
                    "controlled CPAL recycle omitted lifecycle evidence: {recovery:?}",
                );
                let evidence = serde_json::json!({
                    "request_to_loss_us": recovery.request_to_loss_us,
                    "request_to_synthetic_us": recovery.request_to_synthetic_us,
                    "request_to_reopen_us": recovery.request_to_reopen_us,
                    "request_to_recovered_us": recovery.request_to_recovered_us,
                });
                eprintln!("MONDRIAN_CPAL_RECOVERY_JSON={evidence}");
                Ok((
                    state
                        .audio_playback_snapshot()
                        .output
                        .context("recovered CPAL output disappeared")?
                        .stream_generation,
                    evidence,
                ))
            }
            #[cfg(not(feature = "validation"))]
            {
                let _ = (state, realtime, gpu_summary);
                Ok((stream_generation, serde_json::Value::Null))
            }
        },
    )
}

#[cfg(all(target_os = "macos", feature = "validation"))]
#[test]
#[ignore = "requires real video/audio, Metal, and two physical CoreAudio defaults; external runner changes and restores the system default"]
fn playback_cpal_av_physical_default_device_roundtrip() -> anyhow::Result<()> {
    let media_path = std::env::var_os("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")
        .map(PathBuf::from)
        .context("physical A/V test requires MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?;
    run_cpal_av_external_smoke(
        media_path,
        "playback_cpal_av_physical_default_device_roundtrip",
        CpalAvProbe::RequiredVideo,
        None,
        |_, _| Ok(()),
        physical_cpal_av_default_device_roundtrip,
    )
}

#[path = "perf_native_eq.rs"]
mod perf_native_eq;

#[path = "perf_native_clap_device.rs"]
mod perf_native_clap_device;

#[path = "perf_native_vst3_device.rs"]
mod perf_native_vst3_device;

#[test]
#[ignore = "requires a physical output, current Product, VST3 sidechain fixture and external audio"]
fn playback_native_vst3_aux_restart_physical_output_smoke() -> anyhow::Result<()> {
    run_native_vst3_aux_device(
        "app::perf_tests::playback_native_vst3_aux_restart_physical_output_smoke",
        NativeVst3AuxDeviceCase::Startup,
    )
}

#[test]
#[ignore = "requires a physical output, current Product, VST3 sidechain fixture and external audio"]
fn playback_native_vst3_aux_restart_after_device_output() -> anyhow::Result<()> {
    run_native_vst3_aux_device(
        "app::perf_tests::playback_native_vst3_aux_restart_after_device_output",
        NativeVst3AuxDeviceCase::Live,
    )
}

#[test]
#[ignore = "requires a physical output, current Product, VST3 sidechain fixture and external audio"]
fn playback_native_vst3_aux_restart_inside_loop() -> anyhow::Result<()> {
    run_native_vst3_aux_device(
        "app::perf_tests::playback_native_vst3_aux_restart_inside_loop",
        NativeVst3AuxDeviceCase::Loop,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeVst3AuxDeviceCase {
    Startup,
    Live,
    Loop,
}

fn run_native_vst3_aux_device(test: &str, case: NativeVst3AuxDeviceCase) -> anyhow::Result<()> {
    use mondrian_audio::{
        AudioProcessingMode, AudioRenderContract, DiscoveredVst3AudioProcessorSpecResolver,
        IsolatedAudioProcessorResolver,
    };
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(test)? {
        return Ok(());
    }
    let path = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .with_context(|| format!("{name} is required"))
    };
    let catalog = Arc::new(DiscoveredVst3AudioProcessorSpecResolver::discover(
        path("MONDRIAN_VST3_TEST_HELPER")?,
        [path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")?],
    )?);
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: mondrian_core::AudioChannelLayout::Stereo,
        max_block_frames: crate::app::audio_rendering::MAX_AUDIO_RENDER_BLOCK_FRAMES,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut state = b"MSS1".to_vec();
    state.extend_from_slice(&1_u32.to_le_bytes());
    state.extend_from_slice(&0.5_f64.to_le_bytes());
    // The fixture requests the same narrower Aux bus in all three cases.
    let fixture_mode: u32 = match case {
        NativeVst3AuxDeviceCase::Startup => 21,
        NativeVst3AuxDeviceCase::Live => 28,
        NativeVst3AuxDeviceCase::Loop => 29,
    };
    state.extend_from_slice(&fixture_mode.to_le_bytes());
    let class = &catalog.descriptors()[0].class_id;
    let instance = catalog.create_instance(class, render, Some(state))?;
    let request = mondrian_core::NativeAudioReprepareRequest::Vst3Restart { flags: 2 | 8 };
    let playback_loop = if case == NativeVst3AuxDeviceCase::Loop {
        Some(mondrian_core::TimelineTimeRange::new(
            TimelineTime::new(1, 2)?,
            TimelineTime::new(5, 2)?,
        )?)
    } else {
        None
    };
    run_cpal_av_external_smoke(
        path("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?,
        test,
        CpalAvProbe::Smoke,
        Some(NativeCpalSmokeProcessor {
            instance,
            resolver: Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
            startup_reprepare: (case == NativeVst3AuxDeviceCase::Startup).then_some(request),
            note: None,
            playback_loop,
        }),
        |_, _| Ok(()),
        |state, realtime, gpu_summary, generation| {
            if case == NativeVst3AuxDeviceCase::Startup {
                return Ok((generation, serde_json::Value::Null));
            }
            let loop_before = if playback_loop.is_some() {
                let range = state.playback_engine.sample_loop().context("VST3 playback loop")?;
                verify_physical_loop_wrap(state, realtime, gpu_summary, range, generation)?;
                Some((
                    range,
                    loop_output_sample(state, range)?,
                    state.audio_playback_snapshot().generation,
                ))
            } else {
                None
            };
            let callback_interval = if let Some((range, first_wrap, _)) = loop_before {
                let rate = i64::from(range.start().rate().hz());
                let cycle_samples = range.end().samples_since(range.start())?;
                let next_wrap =
                    first_wrap.checked_add(cycle_samples).context("loop sample overflow")?;
                (
                    TimelineTime::new(first_wrap, rate)?,
                    TimelineTime::new(next_wrap, rate)?,
                )
            } else {
                (TimelineTime::new(1, 1)?, TimelineTime::new(3, 1)?)
            };
            let frame_before = state.current_frame();
            realtime.finish_realtime()?;
            let authority = wait_for_native_cpal_reprepare(
                state,
                Instant::now() + Duration::from_secs(30),
                request,
                Some(callback_interval),
                None,
                None,
            )?;
            anyhow::ensure!(
                state.is_playing()
                    && (loop_before.is_some() || state.current_frame() >= frame_before)
            );
            gpu_summary.activation_readiness = Some(ActivationReadinessTiming::default());
            let resumed_generation = wait_for_production_av_qualification(
                realtime,
                state,
                gpu_summary,
                Duration::from_secs(30),
            )?;
            anyhow::ensure!(
                resumed_generation == generation,
                "Aux configuration change replaced the physical stream"
            );
            authority.verifier.validate(&authority.resumed)?;
            let NativeCpalReprepareRetirement { quiesced, held_anchor, installation_observed_at } =
                authority
                    .retirement
                    .context("live Aux restart must finalize the retiring callback interval")?;
            let audio = state.audio_playback_snapshot();
            let resumed = audio.output.context("no resumed physical callback snapshot")?;
            let resumed_anchor = audio.media_anchor.context("new PCM has no media anchor")?;
            anyhow::ensure!(
                quiesced.stream_generation == resumed.stream_generation
                    && quiesced.contract == resumed.contract,
                "native restart changed the physical device contract"
            );
            // The frozen project position and the device activation sample
            // name different instants. Media aligns the latter to the
            // projected playback time of the next callback.
            let activation_advance_samples = resumed_anchor.samples_since(held_anchor)?;
            anyhow::ensure!(
                activation_advance_samples >= 0,
                "new PCM started before the finalized hold: {held_anchor:?} -> {resumed_anchor:?}"
            );
            let resumed_activation = resumed
                .captured_at
                .checked_sub(resumed.active_duration.context("resumed output was inactive")?)
                .context("resumed activation timestamp underflowed")?;
            let quiesced_to_installation = installation_observed_at
                .checked_duration_since(quiesced.captured_at)
                .context("installation was observed before output quiescence")?;
            let installation_to_activation = resumed_activation
                .checked_duration_since(installation_observed_at)
                .context("output became active before native installation was observed")?;
            let quiesced_to_activation = quiesced_to_installation + installation_to_activation;
            let timing = gpu_summary.activation_readiness.take().context("no readiness probe")?;
            let observed_since_installation = |at: Option<Instant>| {
                at.and_then(|at| at.checked_duration_since(installation_observed_at))
                    .map(|elapsed| elapsed.as_micros())
            };
            let installation_to_pcm_observation =
                observed_since_installation(timing.pcm_ready_at).context("no PCM readiness")?;
            let installation_to_video_gate =
                observed_since_installation(timing.video_ready_at).context("no video gate")?;
            anyhow::ensure!(
                installation_to_video_gate <= installation_to_activation.as_micros(),
                "output activated before the exact picture and startup horizon were ready"
            );
            // The quiesced snapshot can already include inactive callbacks.
            // Counting only those after it gives a lower bound on submitted
            // silence. It excludes device buffering and acoustic latency.
            let inactive_callback_frames = resumed
                .inactive_callback_frames
                .checked_sub(quiesced.inactive_callback_frames)
                .context("same-stream inactive callback counter moved backwards")?;
            let loop_restart = if let Some((range, before, old_pcm)) = loop_before {
                let after = loop_output_sample(state, range)?;
                anyhow::ensure!(
                    audio.generation != old_pcm && after >= before,
                    "VST3 loop restart did not advance PCM ownership on the continuous clock"
                );
                verify_physical_loop_wrap(state, realtime, gpu_summary, range, generation)?;
                Some(serde_json::json!({
                    "first_wrap_sample": before,
                    "resumed_sample": after,
                    "next_wrap_sample": loop_output_sample(state, range)?,
                }))
            } else {
                None
            };
            Ok((
                resumed_generation,
                serde_json::json!({
                    "old_stream": generation,
                    "held_sample": held_anchor.sample(),
                    "resumed_sample": resumed_anchor.sample(),
                    "activation_advance_samples": activation_advance_samples,
                    "quiesced_to_installation_us": quiesced_to_installation.as_micros(),
                    "installation_to_first_pcm_ready_observation_us": installation_to_pcm_observation,
                    "installation_to_first_video_gate_ready_us": installation_to_video_gate,
                    "installation_to_activation_us": installation_to_activation.as_micros(),
                    "quiesced_to_activation_us": quiesced_to_activation.as_micros(),
                    "inactive_callback_frames_lower_bound": inactive_callback_frames,
                    "native_generations": authority.generations,
                    "prior_callback_sample": authority.prior_callback_sample,
                    "frame_before": frame_before,
                    "frame_after": state.current_frame(),
                    "loop_restart": loop_restart,
                }),
            ))
        },
    )
}

fn loop_output_sample(
    state: &AppState,
    range: mondrian_core::AudioSampleLoop,
) -> anyhow::Result<i64> {
    let clock = &state.playback_engine;
    anyhow::ensure!(
        clock.sample_loop() == Some(range),
        "native reprepare lost the loop range"
    );
    Ok(clock
        .authoritative_audio_sample_position_at(
            state.playback_epoch(),
            clock.monotonic_high_water(),
            range.start().rate(),
        )?
        .sample())
}

fn verify_physical_loop_wrap(
    state: &mut AppState,
    realtime: &mut HeadlessRealtimePlaybackSession,
    gpu: &mut HeadlessViewerGpuExecutionSummary,
    range: mondrian_core::AudioSampleLoop,
    stream: u64,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let pcm = state.audio_playback_snapshot().generation;
    let epoch = state.playback_epoch();
    let mut previous_frame = state.current_frame();
    let mut previous_sample = loop_output_sample(state, range)?;
    while Instant::now() < deadline {
        realtime.run_production_av_interval(
            state,
            gpu,
            deadline.saturating_duration_since(Instant::now()),
        )?;
        let audio = state.audio_playback_snapshot();
        let output = audio.output.context("physical output after loop reprepare")?;
        let sample = loop_output_sample(state, range)?;
        anyhow::ensure!(
            output.active
                && output.stream_generation == stream
                && output.stream_underrun_frames == 0
                && audio.generation == pcm
                && state.playback_epoch() == epoch
                && sample >= previous_sample,
            "loop continuation changed the device or clock: {audio:?}"
        );
        let frame = state.current_frame();
        if frame < previous_frame {
            return Ok(());
        }
        previous_frame = frame;
        previous_sample = sample;
    }
    anyhow::bail!("physical playback did not wrap")
}

struct NativeCpalSmokeProcessor {
    instance: mondrian_timeline::audio::AudioProcessorInstance,
    resolver: Arc<dyn mondrian_audio::AudioProcessorResolver>,
    startup_reprepare: Option<mondrian_core::NativeAudioReprepareRequest>,
    note: Option<NativeCpalNote>,
    playback_loop: Option<mondrian_core::TimelineTimeRange>,
}

struct NativeCpalNote {
    port_key: String,
    start: TimelineTime,
    end: TimelineTime,
    expected_opaque_state: Option<Vec<u8>>,
}

struct NativeCpalReprepare {
    verifier: mondrian_core::AudioOwnerInstallationVerifier,
    resumed: mondrian_core::AudioOwnerInstallationClaim,
    generations: [u64; 3],
    prior_callback_sample: Option<i64>,
    retirement: Option<NativeCpalReprepareRetirement>,
    required_output: Option<mondrian_media::RealtimeAudioOutputSnapshot>,
    quiescence_observed_at: Option<Instant>,
    installed_output: Option<mondrian_media::RealtimeAudioOutputSnapshot>,
    pending_poll_wait: Duration,
}

struct NativeCpalReprepareRetirement {
    quiesced: mondrian_media::RealtimeAudioOutputSnapshot,
    held_anchor: mondrian_core::AudioSamplePosition,
    installation_observed_at: Instant,
}

fn wait_for_native_cpal_reprepare(
    state: &mut AppState,
    deadline: Instant,
    expected_request: mondrian_core::NativeAudioReprepareRequest,
    retiring_callback_interval: Option<(TimelineTime, TimelineTime)>,
    editor: Option<&crate::app::product_action::AudioNativeEditorPayload>,
    outgoing_registration: Option<&mondrian_core::AudioOwnerInstallationVerifier>,
) -> anyhow::Result<NativeCpalReprepare> {
    observe_native_cpal_reprepare(
        state,
        deadline,
        Some(expected_request),
        retiring_callback_interval,
        editor,
        outgoing_registration,
    )?
    .context("required native restart was not observed")
}

/// Before pinning an exact startup A/V epoch, settle any actual native restart
/// or prove that the initial PCM is ready. Required edit/Note restarts still
/// demand their exact request and cannot complete on mere PCM readiness.
fn observe_native_cpal_reprepare(
    state: &mut AppState,
    deadline: Instant,
    expected_request: Option<mondrian_core::NativeAudioReprepareRequest>,
    retiring_callback_interval: Option<(TimelineTime, TimelineTime)>,
    editor: Option<&crate::app::product_action::AudioNativeEditorPayload>,
    outgoing_registration: Option<&mondrian_core::AudioOwnerInstallationVerifier>,
) -> anyhow::Result<Option<NativeCpalReprepare>> {
    use mondrian_media::{
        AudioPcmNativeAuthorHandoffStatus, AudioPcmNativeReprepareStatus, AudioPcmRenderer,
        AudioPlaybackEvent,
    };
    let mut verifier = state
        .native_audio_renderer
        .as_ref()
        .and_then(|source| source.upgrade())
        .and_then(|source| source.owner_installation_verifier())
        .context("physical reprepare requires the original native playback Source")?;
    let mut author_seed = None;
    let mut pending = None;
    let mut terminal = None;
    let mut quiesced_output = None;
    let mut required_output = None;
    let mut quiescence_observed_at = None;
    let mut installed_output = None;
    let mut pending_poll_wait = Duration::ZERO;
    let speedy_poll_limit = std::env::var_os("MONDRIAN_TEST_REPREPARE_YIELD")
        .is_some()
        .then(|| Duration::from_millis(150));
    while terminal.is_none() {
        state.pump_audio_output_without_clock_commit_observed(&mut |state, event| {
            if terminal.is_some() {
                return;
            }
            match event {
                AudioPlaybackEvent::NativeAuthorHandoffObserved {
                    proposal,
                    status: AudioPcmNativeAuthorHandoffStatus::Acknowledged { .. },
                    ..
                } if editor.is_some_and(|editor| proposal.target().instance == editor.processor_id) => {
                    author_seed = proposal.state().cloned();
                }
                AudioPlaybackEvent::NativeReprepareRequired {
                    pending_generation, notice, final_output, final_media_anchor, ..
                } => {
                    let observation = (|| -> anyhow::Result<_> {
                        anyhow::ensure!(pending.is_none(), "unexpected second native restart");
                        anyhow::ensure!(
                            expected_request.is_none_or(|expected| notice.request == expected),
                            "unexpected native restart: {notice:?}"
                        );
                        if let Some(editor) = editor {
                            let seed = author_seed.as_ref().context("no saved state acknowledged before restart")?;
                            let sequence = state.active_sequence().context("active native editor sequence")?;
                            let processor = sequence.audio_program.outputs[0].strip.pre_fader.processors
                                .iter().find(|processor| processor.id == editor.processor_id)
                                .context("project processor after the native editor edit")?;
                            anyhow::ensure!(
                                processor.opaque_state.as_ref() == Some(seed),
                                "the project did not commit the acknowledged plugin state"
                            );
                            let current = state.native_audio_renderer
                                .as_ref()
                                .and_then(|source| source.upgrade())
                                .and_then(|source| source.owner_installation_verifier())
                                .context("native Source after the author edit")?;
                            anyhow::ensure!(
                                current.same_source(&verifier) && !current.same_registration(&verifier),
                                "expected a fresh author registration on the same Source"
                            );
                            verifier = current;
                        } else if let Some(replaced) = outgoing_registration {
                            // Rack authoring can prepare a new Source in the background.
                            // The Required event is the first proof that this Source is
                            // installed and actually requested native reconfiguration.
                            let current = state.native_audio_renderer
                                .as_ref()
                                .and_then(|source| source.upgrade())
                                .and_then(|source| source.owner_installation_verifier())
                                .context("native Source that requested reprepare after Rack edit")?;
                            anyhow::ensure!(
                                current.same_source(replaced)
                                    && !current.same_registration(replaced)
                                    && matches!(
                                        replaced.current_claim(),
                                        Err(mondrian_core::AudioOwnerInstallationError::Superseded)
                                    ),
                                "Rack restart did not supersede the outgoing Runtime registration"
                            );
                            verifier = current;
                        }
                        let prior_callback_sample = if let Some((start, end)) = retiring_callback_interval {
                            let output = final_output.context("native restart has no retiring device")?;
                            let anchor = final_media_anchor.context("native restart has no media anchor")?;
                            anyhow::ensure!(
                                output.active && !output.stream_failed && output.stream_underrun_frames == 0
                                    && output.active_callback_consumed_frames > 0
                                    && output.contract.sample_rate == anchor.rate().hz(),
                                "retiring physical output lacked continuous callback evidence: {output:?}"
                            );
                            let sample = anchor.sample()
                                .checked_add(i64::try_from(output.active_callback_consumed_frames)?)
                                .context("retiring device callback position overflowed")?;
                            let time = TimelineTime::new(sample, i64::from(anchor.rate().hz()))?;
                            anyhow::ensure!(
                                start < time && time < end,
                                "device callback consumption at {time:?} missed the required interval {start:?}..{end:?}"
                            );
                            Some(sample)
                        } else {
                            None
                        };
                        Ok((*pending_generation, verifier.current_claim()?.generation(), prior_callback_sample))
                    })();
                    match observation {
                        Ok(observed) => {
                            pending = Some(observed);
                            required_output = state.audio_playback_snapshot().output;
                        }
                        Err(error) => terminal = Some(Err(error)),
                    }
                }
                AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                    pending_generation,
                    final_output,
                    final_media_anchor,
                } if pending.as_ref().is_some_and(|(expected, _, _)| expected == pending_generation) =>
                {
                    quiescence_observed_at = Some(Instant::now());
                    if let (Some(output), Some(_)) = (final_output, final_media_anchor)
                        && !output.active && !output.stream_failed && output.stream_underrun_frames == 0
                    {
                        quiesced_output = Some(*output);
                    }
                }
                AudioPlaybackEvent::NativeReprepareObserved { generation, status, .. } => {
                    let installation_observed_at = Instant::now();
                    installed_output = state.audio_playback_snapshot().output;
                    terminal = Some((|| -> anyhow::Result<_> {
                        let Some((expected, before, prior_callback_sample)) = pending else {
                            anyhow::bail!("native restart settled without a pending notice");
                        };
                        let AudioPcmNativeReprepareStatus::Settled { installed_generation } =
                            status
                        else {
                            anyhow::bail!("native restart did not settle: {status:?}");
                        };
                        anyhow::ensure!(
                            expected == *generation
                                && before < *installed_generation
                                && verifier.current_claim()?.generation() == *installed_generation,
                            "native restart settled a different generation: {status:?}"
                        );
                        // This observer runs before the terminal App handler
                        // releases the finalized hold and starts fresh PCM.
                        let retirement = quiesced_output
                            .map(|output| {
                                let clock = &state.playback_engine;
                                state.authoritative_audio_anchor(
                                    clock,
                                    clock.monotonic_high_water(),
                                    "qualify_native_reprepare_hold",
                                ).map(|held_anchor| NativeCpalReprepareRetirement {
                                    quiesced: output,
                                    held_anchor,
                                    installation_observed_at,
                                })
                            })
                            .transpose()?;
                        Ok((before, *installed_generation, prior_callback_sample, retirement))
                    })());
                }
                _ => {}
            }
        })?;
        if expected_request.is_none()
            && pending.is_none()
            && terminal.is_none()
            && state.audio_playback_snapshot().activation_preroll_satisfied
        {
            return Ok(None);
        }
        if terminal.is_none() && Instant::now() >= deadline {
            anyhow::bail!(
                "timed out awaiting {expected_request:?}: pending={pending:?}, hold={:?}, audio={:?}",
                state.playback_engine.native_audio_control_hold_ticket(),
                state.audio_playback_snapshot(),
            );
        }
        if terminal.is_none() {
            let start = Instant::now();
            if speedy_poll_limit.zip(required_output).is_some_and(|(limit, output)| {
                start.saturating_duration_since(output.captured_at) < limit
            }) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            if pending.is_some() {
                pending_poll_wait += start.elapsed();
            }
        }
    }
    let (before, installed, prior_callback_sample, retirement) =
        terminal.expect("observed terminal event")?;
    anyhow::ensure!(
        state.playback_engine.native_audio_control_hold_ticket().is_none(),
        "native restart settlement left transport held"
    );
    let resumed = verifier.current_claim()?;
    // The new PCM continuity has a fresh claim on the same runtime.
    anyhow::ensure!(
        resumed.generation() > installed,
        "physical playback did not enter fresh PCM continuity after native installation"
    );
    Ok(Some(NativeCpalReprepare {
        generations: [before.get(), installed.get(), resumed.generation().get()],
        prior_callback_sample,
        retirement,
        required_output,
        quiescence_observed_at,
        installed_output,
        pending_poll_wait,
        verifier,
        resumed,
    }))
}

#[test]
#[ignore = "two hours of real-time playback with a physical audio device and external video"]
fn playback_cpal_av_two_hour_soak() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry("app::perf_tests::playback_cpal_av_two_hour_soak")? {
        return Ok(());
    }
    let media_path = std::env::var_os("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")
        .map(PathBuf::from)
        .context("A/V soak requires MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?;
    run_cpal_av_external_smoke(
        media_path,
        "playback_cpal_av_two_hour_soak",
        CpalAvProbe::TwoHourSoak,
        None,
        |_, _| Ok(()),
        |_, _, _, generation| Ok((generation, serde_json::Value::Null)),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CpalAvProbe {
    Smoke,
    #[cfg(all(target_os = "macos", feature = "validation"))]
    RequiredVideo,
    TwoHourSoak,
}

fn run_cpal_av_external_smoke(
    media_path: PathBuf,
    scenario: &str,
    probe: CpalAvProbe,
    native: Option<NativeCpalSmokeProcessor>,
    after_playback: impl FnOnce(&mut AppState, &Path) -> anyhow::Result<()>,
    recover: impl FnOnce(
        &mut AppState,
        &mut HeadlessRealtimePlaybackSession,
        &mut HeadlessViewerGpuExecutionSummary,
        u64,
    ) -> anyhow::Result<(u64, serde_json::Value)>,
) -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let _diagnostic_tracing = playback_diagnostic_tracing();
    let media_info = probe_media_info(&media_path)?;
    let video_source = media_info.video_streams.first().cloned();
    anyhow::ensure!(
        probe == CpalAvProbe::Smoke || video_source.is_some(),
        "physical A/V requires video"
    );
    let audio_stream_duration = media_info
        .primary_audio()
        .and_then(|audio| audio.duration)
        .context("CPAL smoke requires a proven primary-audio stream duration")?;
    let exercise_native = native.is_some();
    let startup_reprepare = native.as_ref().and_then(|processor| processor.startup_reprepare);
    let playback_loop = native.as_ref().and_then(|processor| processor.playback_loop);
    let note = native
        .as_ref()
        .and_then(|processor| processor.note.as_ref())
        .map(|note| (note.start, note.end));
    let expected_native_state = native.as_ref().and_then(|processor| {
        let expected = processor.note.as_ref()?.expected_opaque_state.as_ref()?;
        Some((processor.instance.id, expected.clone()))
    });
    let minimum_frames = if exercise_native { 120 } else { 8 };
    let frame_interval_ns = 1_000_000_000u64
        .saturating_mul(1_001)
        .checked_div(30_000)
        .context("resolve 30000/1001 frame interval")?;
    const SOAK: Duration = Duration::from_secs(2 * 60 * 60);
    // The first observation may already be ready when measurement starts.
    let frame_count = if probe == CpalAvProbe::TwoHourSoak {
        usize::try_from(SOAK.as_nanos().div_ceil(u128::from(frame_interval_ns)))? + 2
    } else {
        env_usize_clamped(
            "MONDRIAN_AUDIO_EXTERNAL_SMOKE_FRAMES",
            minimum_frames,
            minimum_frames,
            3_600,
        )
    };
    let required_duration =
        Duration::from_nanos((frame_count as u64).saturating_mul(frame_interval_ns));
    anyhow::ensure!(
        audio_stream_duration >= required_duration,
        "CPAL smoke audio is too short: {audio_stream_duration:?} < {required_duration:?}"
    );
    if let Some(video) = &video_source {
        let duration = video.duration.context("CPAL A/V smoke requires a proven video duration")?;
        anyhow::ensure!(
            duration >= required_duration,
            "CPAL A/V smoke video is too short: {duration:?} < {required_duration:?}",
        );
    }
    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_cpal_av_smoke_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let result = (|| {
        let sequence_frame_count = audio_stream_duration
            .as_nanos()
            .checked_div(u128::from(frame_interval_ns))
            .and_then(|frames| usize::try_from(frames).ok())
            .unwrap_or(frame_count)
            .saturating_sub(1)
            .max(frame_count.saturating_add(2));
        let state = build_professional_cpal_av_state(
            &root_dir,
            &media_path,
            media_info,
            sequence_frame_count,
            native,
        )?;
        let (mut report, closure) = run_with_realtime_perf_gpu_factory(
            state,
            HeadlessViewerGpuAdapter::new,
            |state, realtime| {
                install_perf_timeline_render_cache(
                    realtime.preview()?,
                    &root_dir.join("cpal-smoke-render-cache"),
                )?;
                let mut gpu_summary = HeadlessViewerGpuExecutionSummary {
                    adapter: Some(realtime.gpu()?.adapter_info().clone()),
                    ..HeadlessViewerGpuExecutionSummary::default()
                };
                state.seek(0)?;
                {
                    let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                    wait_for_headless_gpu_ready(
                        preview_service,
                        state,
                        gpu_adapter,
                        &mut gpu_summary,
                        Duration::from_secs(30),
                    )?;
                }
                if let Some(range) = playback_loop {
                    state.play_with_loop(range)?;
                } else {
                    state.play()?;
                }
                let mut native_before = if let Some(request) = startup_reprepare {
                    // A native restart intentionally starts a fresh transport epoch.
                    // Settle startup control before asking the A/V driver to pin the
                    // exact current picture and physical clock to that epoch.
                    Some(wait_for_native_cpal_reprepare(
                        state,
                        Instant::now() + Duration::from_secs(30),
                        request,
                        None,
                        None,
                        None,
                    )?)
                } else if exercise_native && note.is_none() {
                    let deadline = Instant::now() + Duration::from_secs(30);
                    let mut startup = None;
                    while let Some(restart) =
                        observe_native_cpal_reprepare(state, deadline, None, None, None, None)?
                    {
                        startup = Some(restart);
                    }
                    startup
                } else {
                    None
                };
                if let Some(note) = note {
                    // Establish the exact initial picture and an advancing audio
                    // clock before observing the one-shot native event. The full
                    // stability window belongs to the resumed epoch below.
                    realtime.begin_realtime(state, None)?;
                    realtime.complete_current_av_opportunity(
                        state,
                        &mut gpu_summary,
                        Duration::from_secs(30),
                    )?;
                    realtime.finish_realtime()?;
                    native_before = Some(wait_for_native_cpal_reprepare(
                        state,
                        Instant::now() + Duration::from_secs(30),
                        mondrian_core::NativeAudioReprepareRequest::ClapRestart,
                        Some(note),
                        None,
                        None,
                    )?);
                }
                let stream_generation = wait_for_production_av_qualification(
                    realtime,
                    state,
                    &mut gpu_summary,
                    Duration::from_secs(30),
                )?;
                // Optional startup control is qualified at the initial stable
                // physical output. The subsequent recovery callback may
                // deliberately replace that exact installation registration.
                // Its own oracle qualifies the new owner independently.
                let startup_generations = if startup_reprepare.is_none() && note.is_none() {
                    if let Some(reprepare) = native_before.take() {
                        reprepare.verifier.validate(&reprepare.resumed)?;
                        Some(reprepare.generations)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let (stream_generation, recovery) =
                    recover(state, realtime, &mut gpu_summary, stream_generation)?;
                let prepared_memory = ProfessionalProcessMemorySampler::prepare()?;
                state.begin_playback_evidence_run(
                    mondrian_playback::PlaybackEvidenceConfig::default(),
                )?;
                let observation_started = Instant::now();
                let process_memory_sampler = prepared_memory.start(observation_started)?;
                let mut process_memory_evidence = PreviewProcessMemoryEvidenceCollector::default();
                let mut readiness = PreviewReadinessCounts::default();
                for _ in 0..frame_count {
                    let sample = realtime.run_production_av_interval(
                        state,
                        &mut gpu_summary,
                        Duration::from_secs(30),
                    )?;
                    record_headless_preview_readiness(&mut readiness, sample);
                }
                let observation_duration = observation_started.elapsed();
                process_memory_evidence.observe_playback_duration(
                    observation_duration.as_micros().min(u128::from(u64::MAX)) as u64,
                );
                for sample in process_memory_sampler.finish()? {
                    process_memory_evidence.observe_playback(sample.observed_at_us, sample.sample);
                }
                process_memory_evidence
                    .observe_post_stress(SystemPlatformService.product_process_tree_memory());
                let process_memory = process_memory_evidence.report();
                state.pump_audio_output()?;
                let audio = state.audio_playback_snapshot();
                let output = audio.output.context("CPAL smoke produced no output snapshot")?;
                anyhow::ensure!(
                    audio.state == mondrian_media::AudioPlaybackState::Active,
                    "{audio:?}"
                );
                anyhow::ensure!(
                    output.stream_generation == stream_generation
                        && output.active_callback_consumed_frames > 0
                        && !output.stream_failed,
                    "{output:?}"
                );
                if probe == CpalAvProbe::TwoHourSoak {
                    anyhow::ensure!(
                        observation_duration >= SOAK
                            && output.stream_underrun_frames == 0
                            && audio.render_substitution_count == 0
                            && audio.underrun_recovery_count == 0,
                        "A/V soak failed after {observation_duration:?}: {audio:?}",
                    );
                }
                if exercise_native {
                    anyhow::ensure!(
                        output.stream_underrun_frames == 0
                            && audio.render_substitution_count == 0
                            && audio.render_generation_recovery_count == 0
                            && audio.underrun_recovery_count == 0
                            && state
                                .native_audio_renderer
                                .as_ref()
                                .and_then(|owner| owner.upgrade())
                                .is_some(),
                        "native audio did not sustain the physical callback: {audio:?}",
                    );
                }
                let prior_note_callback_sample =
                    native_before.as_ref().and_then(|reprepare| reprepare.prior_callback_sample);
                let mut state_publication_generation = None;
                let native_reprepare = if let Some(reprepare) = native_before {
                    if let Some((processor_id, expected)) = &expected_native_state {
                        use mondrian_media::AudioPcmRenderer;
                        let current = state
                            .native_audio_renderer
                            .as_ref()
                            .and_then(|owner| owner.upgrade())
                            .and_then(|owner| owner.owner_installation_verifier())
                            .context("dirty restart lost its native Source")?;
                        let claim = current.current_claim()?;
                        anyhow::ensure!(
                            current.same_source(&reprepare.verifier)
                                && claim.generation() > reprepare.resumed.generation(),
                            "dirty restart did not advance the resumed native Source"
                        );
                        let instance = state
                            .active_sequence()
                            .context("dirty restart lost its sequence")?
                            .audio_program
                            .track_channels
                            .values()
                            .flat_map(|track| track.strip.pre_fader.processors.iter())
                            .find(|instance| instance.id == *processor_id)
                            .context("dirty restart lost its authored processor")?;
                        anyhow::ensure!(
                            instance.opaque_state.as_ref().map(AsRef::as_ref)
                                == Some(expected.as_slice()),
                            "dirty restart did not write the expected state to its authored processor"
                        );
                        state_publication_generation = Some(claim.generation().get());
                    } else {
                        reprepare.verifier.validate(&reprepare.resumed)?;
                    }
                    Some(reprepare.generations)
                } else {
                    startup_generations
                };
                anyhow::ensure!(
                    state.playback_clock_master()
                        == Some(mondrian_playback::ClockMaster::AudioDevice),
                    "CPAL smoke did not retain Audio Device Clock Master: {:?}",
                    state.playback_diagnostic_snapshot(),
                );
                anyhow::ensure!(
                    gpu_summary.presented_unique_frame_completions > 0,
                    "CPAL smoke completed no exact-current headless GPU Frame Demand"
                );
                anyhow::ensure!(
                    gpu_summary.successor_preparation_ready > 0,
                    "CPAL smoke established no exact immediate-successor preparation"
                );
                let evidence = state.playback_evidence_report();
                anyhow::ensure!(
                    evidence.deliveries.rejected == 0,
                    "CPAL smoke observed rejected terminal deliveries: {:?}",
                    evidence.deliveries
                );
                if let Some(video) = &video_source {
                    anyhow::ensure!(
                        readiness.ready == frame_count
                            && readiness.loading == 0
                            && readiness.stale == 0
                            && readiness.unavailable == 0
                            && readiness.missed_deadline == 0,
                        "coupled media A/V did not present every requested frame: {readiness:?}",
                    );
                    anyhow::ensure!(
                        !gpu_summary.output_extents.is_empty()
                            && gpu_summary
                                .output_extents
                                .iter()
                                .all(|extent| extent.width == video.width
                                    && extent.height == video.height),
                        "coupled media A/V changed the authored full raster: {:?}",
                        gpu_summary.output_extents,
                    );
                }
                state.pause()?;
                let coordinator_timing = realtime.finish_realtime()?;
                after_playback(state, &root_dir)?;
                Ok(serde_json::json!({
                    "scenario": scenario,
                    "audio_recovery": recovery,
                    "native_reprepare_generations": native_reprepare,
                    "prior_note_callback_sample": prior_note_callback_sample,
                    "observation_duration_us": observation_duration.as_micros(),
                    "state_publication_generation": state_publication_generation,
                    "video_source": video_source,
                    "gpu_execution": gpu_summary,
                    "preview_diagnostics": realtime.preview()?.diagnostics(),
                    "stream_generation": stream_generation,
                    "active_callback_consumed_frames": output.active_callback_consumed_frames,
                    "callback_count": output.callback_count,
                    "underrun_frames": output.underrun_frames(),
                    "gpu_output_observations": gpu_summary.published_output_observations,
                    "gpu_presented_demand_completions": gpu_summary.presented_demand_completions,
                    "gpu_presented_unique_frame_completions":
                        gpu_summary.presented_unique_frame_completions,
                    "successor_preparation_attempts":
                        gpu_summary.successor_preparation_attempts,
                    "successor_preparation_ready": gpu_summary.successor_preparation_ready,
                    "prepared_successor_gpu_completions": gpu_summary.prepared_successor_frames,
                    "delivery_phase_error": evidence.delivery_phase_error,
                    "deliveries": evidence.deliveries,
                    "video_readiness": readiness,
                    "coordinator_timing": coordinator_timing,
                    "process_memory": process_memory,
                    "passed": true,
                }))
            },
        )?;
        report["owner_closure"] = serde_json::to_value(closure)?;
        eprintln!("MONDRIAN_PERF_JSON={report}");
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root_dir);
    result
}

#[test]
#[cfg(feature = "validation")]
#[ignore = "professional 30-minute production CPAL + headless Viewer A/V gate; requires long real audio and an output device"]
fn playback_professional_cpal_av_gate() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry("app::perf_tests::playback_professional_cpal_av_gate")? {
        return Ok(());
    }
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let _diagnostic_tracing = playback_diagnostic_tracing();
    let media_path = std::env::var_os("MONDRIAN_PLAYBACK_PROFESSIONAL_AUDIO_MEDIA_PATH")
        .map(PathBuf::from)
        .context(
            "MONDRIAN_PLAYBACK_PROFESSIONAL_AUDIO_MEDIA_PATH is required; this gate never skips",
        )?;
    anyhow::ensure!(
        media_path.exists(),
        "professional audio media path does not exist: {}",
        media_path.display()
    );
    let media_info = probe_media_info(&media_path)
        .with_context(|| format!("probe professional audio media {}", media_path.display()))?;
    let media_probe = AudioPlaybackMediaProbeReport::from_media_info(&media_info)?;
    let frame_interval_ns = Rational::FPS_2997
        .den
        .saturating_mul(1_000_000_000)
        .checked_div(Rational::FPS_2997.num)
        .and_then(|value| u64::try_from(value).ok())
        .context("resolve 30000/1001 frame interval")?;
    let frame_count = professional_min_frame_count_for_interval(frame_interval_ns)?;
    const QUALIFICATION_GUARD_SECONDS: u64 = 30;
    let qualification_guard_frames = usize::try_from(
        30_000u64
            .saturating_mul(QUALIFICATION_GUARD_SECONDS)
            .saturating_add(1_000)
            .checked_div(1_001)
            .unwrap_or(u64::MAX),
    )
    .unwrap_or(usize::MAX);
    let minimum_sequence_frame_count =
        frame_count.saturating_add(qualification_guard_frames).saturating_add(2);
    let required_source_duration_us = (minimum_sequence_frame_count as u128)
        .saturating_mul(u128::from(frame_interval_ns))
        .saturating_add(999)
        .checked_div(1_000)
        .unwrap_or(u128::MAX)
        .min(u128::from(u64::MAX)) as u64;
    media_probe.ensure_observation_coverage(required_source_duration_us)?;
    let sequence_frame_count =
        source_backed_sequence_frame_count(media_probe.proven_duration_us()?, frame_interval_ns)?;
    anyhow::ensure!(
        sequence_frame_count >= minimum_sequence_frame_count,
        "professional CPAL source provides {sequence_frame_count} safe complete frames, fewer than the required {minimum_sequence_frame_count}"
    );
    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_cpal_av_gate_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let result = run_professional_cpal_av_probe(
        &root_dir,
        &media_path,
        media_info,
        media_probe,
        frame_count,
        sequence_frame_count,
    );
    let _ = fs::remove_dir_all(&root_dir);
    result
}

#[cfg(feature = "validation")]
fn run_professional_cpal_av_probe(
    root_dir: &Path,
    media_path: &Path,
    media_info: MediaInfo,
    media_probe: AudioPlaybackMediaProbeReport,
    frame_count: usize,
    sequence_frame_count: usize,
) -> anyhow::Result<()> {
    let state = build_professional_cpal_av_state(
        root_dir,
        media_path,
        media_info,
        sequence_frame_count,
        None,
    )?;
    let ((report, coordinator_timing), closure) = run_with_realtime_perf_gpu_factory(
        state,
        HeadlessViewerGpuAdapter::new,
        |state, realtime| {
            install_perf_timeline_render_cache(
                realtime.preview()?,
                &root_dir.join("professional-cpal-render-cache"),
            )?;
            let mut gpu_summary = HeadlessViewerGpuExecutionSummary {
                adapter: Some(realtime.gpu()?.adapter_info().clone()),
                ..HeadlessViewerGpuExecutionSummary::default()
            };
            let ready_timeout = Duration::from_secs(30);

            state.seek(0)?;
            {
                let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                wait_for_headless_gpu_ready(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut gpu_summary,
                    ready_timeout,
                )?;
            }
            state.play()?;
            let initial_stream_generation = {
                wait_for_production_av_qualification(
                    realtime,
                    state,
                    &mut gpu_summary,
                    ready_timeout,
                )?
            };
            let initial_audio = state.audio_playback_snapshot();

            let prepared_memory = ProfessionalProcessMemorySampler::prepare()?;
            state
                .begin_playback_evidence_run(mondrian_playback::PlaybackEvidenceConfig::default())?;
            let mut process_memory_evidence = PreviewProcessMemoryEvidenceCollector::default();
            let process_memory_probe = SystemPlatformService;
            // Memory evidence covers the same complete production run as transport
            // evidence, including the controlled device-loss/recovery interval. Starting
            // after recovery made a valid 30-minute run appear about one second short.
            let observation_started = Instant::now();
            let process_memory_sampler = prepared_memory.start(observation_started)?;
            let recovery_started = Instant::now();
            state.request_controlled_audio_output_recycle(initial_stream_generation)?;
            let recovery = wait_for_production_av_recovery(
                realtime,
                state,
                &mut gpu_summary,
                initial_audio,
                recovery_started,
            )?;
            gpu_summary = HeadlessViewerGpuExecutionSummary {
                adapter: gpu_summary.adapter.clone(),
                ..HeadlessViewerGpuExecutionSummary::default()
            };
            realtime.begin_realtime_timing_window()?;
            let mut readiness = PreviewReadinessCounts::default();
            // Qualification proves a healthy starting point. The absolute wall deadline
            // bounds the harness while authoritative playback and callback durations,
            // rather than a nominal loop count, decide when evidence is complete.
            const MAX_EVIDENCE_EXTENSION_SECONDS: u64 = 30;
            let observation_deadline = observation_started
                .checked_add(
                    Duration::from_micros(PROFESSIONAL_MIN_OBSERVED_DURATION_US)
                        + Duration::from_secs(MAX_EVIDENCE_EXTENSION_SECONDS),
                )
                .context("derive professional CPAL observation deadline")?;
            let observation_start_frame =
                usize::try_from(state.current_frame()).with_context(|| {
                    format!(
                        "professional CPAL observation started at a negative timeline frame {}",
                        state.current_frame()
                    )
                })?;
            let remaining_sequence_frames =
                sequence_frame_count.saturating_sub(observation_start_frame);
            anyhow::ensure!(
                remaining_sequence_frames > frame_count,
                "professional CPAL fixture gap: observation starts at frame {observation_start_frame} with {remaining_sequence_frames} source-backed frames remaining, but the complete evidence window requires more than {frame_count} frames"
            );
            let mut observed_frame_count = 0usize;

            loop {
                let frame_index = observed_frame_count;
                anyhow::ensure!(
                    Instant::now() < observation_deadline,
                    "professional CPAL observation exceeded its 30-second bounded extension; observed_frames={observed_frame_count}, playback_duration_us={}, audio={:?}",
                    state.playback_evidence_report().observed_duration_us,
                    state.audio_playback_snapshot(),
                );
                let sample =
                    realtime.run_production_av_interval(state, &mut gpu_summary, ready_timeout)?;
                record_headless_preview_readiness(&mut readiness, sample);
                observed_frame_count = observed_frame_count
                    .checked_add(1)
                    .context("professional CPAL observation count overflowed")?;
                if !state.is_playing() {
                    let playback_evidence = state.playback_evidence_report();
                    let audio = state.audio_playback_snapshot();
                    anyhow::bail!(
                        "production A/V transport ended before the 30-minute observation completed at frame {frame_index}; observed_frames={observed_frame_count}, playback_duration_us={}, audio={audio:?}",
                        playback_evidence.observed_duration_us,
                    );
                }
                let playback_duration_us = state.playback_evidence_report().observed_duration_us;
                let callback_duration = state
                    .audio_playback_snapshot()
                    .output
                    .and_then(|output| output.active_duration);
                if professional_cpal_observation_complete(
                    frame_count,
                    observed_frame_count,
                    playback_duration_us,
                    callback_duration,
                ) {
                    break;
                }
            }
            process_memory_evidence.observe_playback_duration(
                observation_started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
            );
            for sample in process_memory_sampler.finish()? {
                process_memory_evidence.observe_playback(sample.observed_at_us, sample.sample);
            }
            state.pump_audio_output()?;
            let _ = realtime.pump_preview_completion(state)?;
            let audio_snapshot = state.audio_playback_snapshot();
            let playback_evidence = state.playback_evidence_report();
            let source_cache = state.audio_source_cache_diagnostics();
            state.pause()?;
            let coordinator_timing = realtime.finish_realtime()?;
            {
                let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                settle_headless_preview_and_release_transport_media(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut gpu_summary,
                    ready_timeout,
                )?;
            }
            let gpu_timings = realtime
                .gpu_mut()?
                .finish_gpu_timings()
                .context("finish deferred headless Viewer GPU timestamp maps")?;
            gpu_summary.record_gpu_timings(&gpu_timings);
            gpu_summary.discarded_gpu_timestamp_frames = realtime.gpu()?.discarded_gpu_timings();
            process_memory_evidence
                .observe_post_stress(process_memory_probe.product_process_tree_memory());
            let process_memory_evidence = process_memory_evidence.report();

            anyhow::ensure!(
        readiness
            .ready
            .saturating_add(readiness.loading)
            .saturating_add(readiness.stale)
            .saturating_add(readiness.unavailable)
            .saturating_add(readiness.missed_deadline)
            == observed_frame_count,
        "professional CPAL video-readiness accounting did not close: readiness={readiness:?}, observed={observed_frame_count}"
    );

            let report =
                evaluate_professional_audio_playback(ProfessionalAudioPlaybackObservation {
                    media: &media_probe,
                    recovery,
                    audio: audio_snapshot,
                    source_cache,
                    playback_evidence: &playback_evidence,
                    process_memory: &process_memory_evidence,
                    video_readiness: ProfessionalVideoReadinessObservation {
                        ready: readiness.ready as u64,
                        loading: readiness.loading as u64,
                        stale: readiness.stale as u64,
                        unavailable: readiness.unavailable as u64,
                        missed_deadline: readiness.missed_deadline as u64,
                    },
                    video_coordinator: coordinator_timing.professional_observation(),
                    gpu_presented_frames: gpu_summary.presented_unique_frame_completions as u64,
                });
            Ok((report, coordinator_timing))
        },
    )?;
    let mut published_report = serde_json::to_value(&report)?;
    published_report["owner_closure"] = serde_json::to_value(closure)?;
    published_report["coordinator_timing"] = serde_json::to_value(coordinator_timing)?;
    let report_json = serde_json::to_string(&published_report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;
    anyhow::ensure!(
        report.passed,
        "professional production CPAL A/V gate failed: {:?}; report: {report_json}",
        report.failures
    );
    Ok(())
}

fn wait_for_production_av_qualification(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<u64> {
    let deadline = Instant::now() + timeout;
    realtime.begin_realtime(state, None)?;
    realtime.complete_current_av_opportunity(
        state,
        gpu_summary,
        deadline.saturating_duration_since(Instant::now()),
    )?;
    let mut stable_qualification: Option<(u64, Instant)> = None;
    const QUALIFICATION_STABILITY: Duration = Duration::from_secs(1);
    loop {
        realtime.run_production_av_interval(
            state,
            gpu_summary,
            deadline.saturating_duration_since(Instant::now()),
        )?;
        let now = Instant::now();
        let audio = state.audio_playback_snapshot();
        let qualified_output = (!state.is_playback_priming()
            && state.playback_clock_master() == Some(mondrian_playback::ClockMaster::AudioDevice)
            && audio.state == mondrian_media::AudioPlaybackState::Active)
            .then_some(audio.output)
            .flatten()
            .filter(|output| {
                output.active
                    && !output.stream_failed
                    && output.active_callback_consumed_frames > 0
                    && output.last_callback_age.is_some_and(|age| age <= Duration::from_millis(100))
            });
        if let Some(output) = qualified_output {
            match stable_qualification {
                Some((generation, qualified_at))
                    if generation == output.stream_generation
                        && now.saturating_duration_since(qualified_at)
                            >= QUALIFICATION_STABILITY =>
                {
                    return Ok(output.stream_generation);
                }
                Some((generation, _)) if generation == output.stream_generation => {}
                _ => stable_qualification = Some((output.stream_generation, now)),
            }
        } else {
            stable_qualification = None;
        }
        anyhow::ensure!(
            now < deadline,
            "timed out qualifying real CPAL callback consumption and headless video presentation; audio={audio:?}, clock={:?}, transport={:?}",
            state.playback_clock_master(),
            state.playback_engine.snapshot(),
        );
    }
}

#[cfg(feature = "validation")]
fn wait_for_production_av_recovery(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    initial_audio: AudioPlaybackSnapshot,
    requested_at: Instant,
) -> anyhow::Result<ProfessionalAudioRecoveryObservation> {
    wait_for_production_av_recovery_observed(
        realtime,
        state,
        gpu_summary,
        initial_audio,
        requested_at,
        |_, _| Ok(true),
    )
}

#[cfg(feature = "validation")]
fn wait_for_production_av_recovery_observed(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    initial_audio: AudioPlaybackSnapshot,
    requested_at: Instant,
    mut observe: impl FnMut(&AppState, AudioPlaybackSnapshot) -> anyhow::Result<bool>,
) -> anyhow::Result<ProfessionalAudioRecoveryObservation> {
    const HANDOFF_LIMIT: Duration = Duration::from_secs(5);
    const STABILITY: Duration = Duration::from_secs(1);
    let deadline = requested_at
        .checked_add(HANDOFF_LIMIT + STABILITY)
        .context("derive controlled audio recovery deadline")?;
    let initial_output = initial_audio
        .output
        .context("controlled recycle requires a qualified initial CPAL output")?;
    let initial_lifecycle = initial_audio.output_lifecycle;
    let mut request_to_loss_us = None;
    let mut request_to_synthetic_us = None;
    let mut request_to_reopen_us = None;
    let mut stable_recovery: Option<(u64, Instant)> = None;

    loop {
        // The paired coordinator below services Audio and applies its clock.
        // An extra Audio-only pump here can advance past the driver's retained
        // video opportunity before that same owner accounts for the boundary.
        let now = Instant::now();
        let elapsed_us = now
            .saturating_duration_since(requested_at)
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;
        let audio = state.audio_playback_snapshot();
        let device_qualified = observe(state, audio)?;
        let lifecycle = audio.output_lifecycle;
        if request_to_loss_us.is_none() && lifecycle.lost_count > initial_lifecycle.lost_count {
            request_to_loss_us = Some(elapsed_us);
        }
        if request_to_synthetic_us.is_none()
            && state.playback_clock_master() == Some(mondrian_playback::ClockMaster::Synthetic)
        {
            request_to_synthetic_us = Some(elapsed_us);
        }
        if request_to_reopen_us.is_none()
            && lifecycle.opened_count > initial_lifecycle.opened_count
            && lifecycle
                .last_opened_generation
                .is_some_and(|generation| generation > initial_output.stream_generation)
        {
            request_to_reopen_us = Some(elapsed_us);
        }
        let qualified_output = (device_qualified
            && !state.is_playback_priming()
            && state.playback_clock_master() == Some(mondrian_playback::ClockMaster::AudioDevice)
            && audio.state == mondrian_media::AudioPlaybackState::Active)
            .then_some(audio.output)
            .flatten()
            .filter(|output| {
                output.stream_generation > initial_output.stream_generation
                    && output.active
                    && !output.stream_failed
                    && output.active_callback_consumed_frames > 0
                    && output.last_callback_age.is_some_and(|age| age <= Duration::from_millis(100))
            });
        if let Some(output) = qualified_output {
            match stable_recovery {
                Some((generation, stable_at))
                    if generation == output.stream_generation
                        && now.saturating_duration_since(stable_at) >= STABILITY =>
                {
                    let request_to_recovered_us = stable_at
                        .saturating_duration_since(requested_at)
                        .as_micros()
                        .min(u128::from(u64::MAX))
                        as u64;
                    return Ok(ProfessionalAudioRecoveryObservation {
                        initial_audio,
                        initial_audio_device_stable_us: STABILITY.as_micros() as u64,
                        request_to_loss_us,
                        request_to_synthetic_us,
                        request_to_reopen_us,
                        request_to_recovered_us: Some(request_to_recovered_us),
                        final_audio_device_stable_us: STABILITY.as_micros() as u64,
                    });
                }
                Some((generation, _)) if generation == output.stream_generation => {}
                _ => stable_recovery = Some((output.stream_generation, now)),
            }
        } else {
            stable_recovery = None;
        }
        anyhow::ensure!(
            now < deadline,
            "controlled CPAL recovery did not reach one-second stable Audio Device Clock/Active residency; audio={audio:?}, clock={:?}",
            state.playback_clock_master()
        );
        realtime.run_production_av_interval(
            state,
            gpu_summary,
            deadline.saturating_duration_since(Instant::now()),
        )?;
    }
}

#[cfg(all(target_os = "macos", feature = "validation"))]
fn physical_cpal_av_default_device_roundtrip(
    state: &mut AppState,
    realtime: &mut HeadlessRealtimePlaybackSession,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    initial_generation: u64,
) -> anyhow::Result<(u64, serde_json::Value)> {
    anyhow::ensure!(
        gpu_summary.adapter.as_ref().is_some_and(|adapter| adapter.backend == "Metal"),
        "physical A/V requires an observed Metal adapter",
    );
    let original = state
        .latest_audio_output_device_evidence()
        .context("qualified initial CoreAudio device evidence missing")?;
    let initial_lifecycle = state.audio_playback_snapshot().output_lifecycle;
    let mut observations = Vec::new();
    let mut previous_generation = initial_generation;
    let mut previous_device = original.device_id.clone();
    for returning in [false, true] {
        let initial_audio = state.audio_playback_snapshot();
        let initial_gpu_frames = gpu_summary.presented_unique_frame_completions;
        let requested_at = Instant::now();
        if returning {
            eprintln!("COREAUDIO_DEFAULT_RETURN_READY: restore the original system default output");
        } else {
            eprintln!("COREAUDIO_DEFAULT_CHANGE_READY: select a different system default output");
        }
        let mut callbacks = HashMap::new();
        let mut frozen_loss = None;
        let recovery = wait_for_production_av_recovery_observed(
            realtime,
            state,
            gpu_summary,
            initial_audio,
            requested_at,
            |state, audio| {
                if let Some(output) = audio.output
                    && let Some(previous_count) =
                        callbacks.insert(output.stream_generation, output.callback_count)
                {
                    anyhow::ensure!(
                        output.callback_count >= previous_count,
                        "physical callback counter regressed: {output:?}",
                    );
                }
                if audio.output_lifecycle.lost_count > initial_audio.output_lifecycle.lost_count {
                    let loss = audio
                        .output_lifecycle
                        .last_loss
                        .context("missing retired stream receipt")?;
                    match loss.reason {
                        mondrian_media::RealtimeAudioOutputLossReason::DefaultDeviceChanged => {}
                        mondrian_media::RealtimeAudioOutputLossReason::BackendFailure => {
                            anyhow::ensure!(
                                loss.final_output.stream_failed,
                                "native backend failure lacks evidence"
                            );
                        }
                        reason => anyhow::bail!("unexpected physical device loss: {reason:?}"),
                    }
                    anyhow::ensure!(
                        loss.final_output.stream_generation == previous_generation
                            && !loss.final_output.active,
                        "old physical stream was not retired: {loss:?}",
                    );
                    if let Some(frozen) = frozen_loss {
                        anyhow::ensure!(loss == frozen, "retired callback evidence changed");
                    }
                    frozen_loss = Some(loss);
                }
                let device = state.latest_audio_output_device_evidence();
                Ok(device.is_some_and(|device| {
                    device.device_id != previous_device
                        && (device.device_id == original.device_id) == returning
                }))
            },
        )?;
        let audio = state.audio_playback_snapshot();
        let output = audio.output.context("recovered physical output missing")?;
        let device = state
            .latest_audio_output_device_evidence()
            .context("recovered physical device missing")?;
        anyhow::ensure!(
            frozen_loss.is_some()
                && recovery.request_to_loss_us.is_some()
                && recovery.request_to_reopen_us.is_some(),
            "physical transition omitted its loss/reopen receipts: {recovery:?}",
        );
        anyhow::ensure!(
            audio.active_interval_underrun_frames == 0,
            "physical recovery underrun: {audio:?}"
        );
        anyhow::ensure!(
            gpu_summary.presented_unique_frame_completions > initial_gpu_frames,
            "physical recovery completed no new video frames",
        );
        observations.push(serde_json::json!({
            "returning": returning,
            "device_id": device.device_id,
            "device_name": device.device_name,
            "host": device.host_name,
            "sample_rate": output.contract.sample_rate,
            "channels": output.contract.channels(),
            "stream_generation": output.stream_generation,
            "audio": format!("{audio:?}"),
            "retired_stream": format!("{frozen_loss:?}"),
            "callback_counts_by_generation": callbacks,
            "request_to_loss_us": recovery.request_to_loss_us,
            "request_to_synthetic_us": recovery.request_to_synthetic_us,
            "request_to_reopen_us": recovery.request_to_reopen_us,
            "request_to_recovered_us": recovery.request_to_recovered_us,
            "stable_audio_device_us": recovery.final_audio_device_stable_us,
            "new_unique_gpu_frames": gpu_summary.presented_unique_frame_completions - initial_gpu_frames,
            "output_extents": gpu_summary.output_extents,
            "coordinator_timing": realtime.realtime_timing(),
            "playback_evidence": state.playback_evidence_report(),
            "preview_diagnostics": realtime.realtime_preview_diagnostics()?,
            "gpu_execution": gpu_summary,
        }));
        previous_generation = output.stream_generation;
        previous_device = device.device_id;
    }
    let lifecycle = state.audio_playback_snapshot().output_lifecycle;
    anyhow::ensure!(
        lifecycle.lost_count == initial_lifecycle.lost_count + 2
            && lifecycle.default_device_change_count + lifecycle.backend_loss_count
                == initial_lifecycle.default_device_change_count
                    + initial_lifecycle.backend_loss_count
                    + 2
            && lifecycle.controlled_recycle_count == initial_lifecycle.controlled_recycle_count
            && lifecycle.device_selection_change_count
                == initial_lifecycle.device_selection_change_count
            && lifecycle.deactivation_failed_count == initial_lifecycle.deactivation_failed_count,
        "unexpected physical A/V lifecycle: {lifecycle:?}",
    );
    let evidence = serde_json::json!({"physical_default_roundtrip": observations});
    eprintln!("MONDRIAN_PHYSICAL_CPAL_AV_RECOVERY_JSON={evidence}");
    Ok((previous_generation, evidence))
}

fn build_professional_cpal_av_state(
    root_dir: &Path,
    media_path: &Path,
    media_info: MediaInfo,
    frame_count: usize,
    native: Option<NativeCpalSmokeProcessor>,
) -> anyhow::Result<AppState> {
    let library = AssetLibrary::open(root_dir.join("library"))?;
    let video_extent = media_info
        .video_streams
        .first()
        .map(|video| Resolution { width: video.width, height: video.height });
    let media_asset_id = commit_perf_media_probe(&library, media_path, media_info)?;
    let mut sequence = Sequence::new("Professional CPAL A/V gate");
    sequence.settings.frame_rate = Rational::FPS_2997;
    let time_base = sequence.time_base();
    let duration = tt(frame_count as i64, time_base);
    if let Some(extent) = video_extent {
        configure_preview_media_authored_output(
            &mut sequence,
            PreviewMediaAuthoredOutput::SourceFull,
            extent,
        )?;
        sequence.video_tracks[0].add_clip(Clip::new(
            media_asset_id,
            TimelineTime::ZERO,
            duration,
        )?)?;
    } else {
        let solid_asset_id = library.create_solid_color_asset(Some("CPAL A/V gate picture"))?;
        sequence.video_tracks[0].add_clip(Clip::new_solid_color(
            solid_asset_id,
            mondrian_core::Color::from_rgba8(18, 18, 18, 255),
            TimelineTime::ZERO,
            duration,
        )?)?;
    }
    let audio_track_id = sequence.audio_tracks[0].id;
    if native.as_ref().is_none_or(|processor| processor.note.is_none()) {
        sequence.add_media_audio_clip(
            audio_track_id,
            Clip::new(media_asset_id, TimelineTime::ZERO, duration)?,
            AudioSourceComponentId::primary(),
        )?;
    }
    sequence.playhead = TimelineTime::ZERO;
    sequence.mark_out(duration);
    let sequence_id = sequence.id;
    let mut state = if let Some(NativeCpalSmokeProcessor { instance, resolver, note, .. }) = native
    {
        let strip = &mut sequence.audio_program.outputs[0].strip;
        // Keep the fixture's output marker quiet on the developer's device.
        strip.fader_db = -72.0;
        if let Some(note) = note {
            wire_cpal_note(&mut sequence, audio_track_id, instance, note)?;
        } else {
            strip.pre_fader.processors.push(instance);
        }
        AppState::with_audio_processor_resolver(resolver)
    } else {
        AppState::new()
    };
    state.test_set_asset_library(Some(library));
    state.test_set_active_sequence(sequence_id);
    state.test_set_default_sequence(sequence_id);
    state.test_set_sequences(vec![sequence.clone()]);
    state.test_set_sequence(Some(sequence));
    Ok(state)
}

fn wire_cpal_note(
    sequence: &mut Sequence,
    track_id: mondrian_core::TrackId,
    instance: mondrian_timeline::audio::AudioProcessorInstance,
    note: NativeCpalNote,
) -> anyhow::Result<()> {
    use mondrian_core::{
        AudioChannelLayout, AudioNoteId, AudioNoteLaneId, AuthoringList, MusicalTimeReference,
    };
    use mondrian_timeline::audio::{
        AudioNote, AudioNoteLane, AudioNoteTarget, AudioRoute, AudioRouteDestination,
        AudioRouteSource,
    };
    let processor_id = instance.id;
    sequence.settings.audio_sample_rate = 48_000;
    sequence.settings.audio_channel_layout = AudioChannelLayout::Mono;
    let program = &mut sequence.audio_program;
    program
        .track_channels
        .get_mut(&track_id)
        .context("CPAL Note track missing")?
        .strip
        .pre_fader
        .processors
        .push(instance);
    program.set_constant_musical_time_reference(Some(MusicalTimeReference::new(
        TimelineTime::ZERO,
        TimelineTime::new(1, 2)?,
    )?));
    program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget {
            track_id,
            processor_id,
            input_port_key: note.port_key,
        },
        notes: AuthoringList::from(vec![AudioNote {
            id: AudioNoteId::new(),
            start: note.start,
            end: note.end,
            channel: 0,
            key: 60,
            on_velocity: 0.75,
            off_velocity: 0.25,
            initial_pressure: None,
            pressure_points: None,
            initial_tuning: None,
            parameter_modulations: None,
            tuning_points: None,
        }]),
    });
    let output = program.outputs[0].id;
    program.routes.clear();
    program.routes.push(AudioRoute::new(
        AudioRouteSource::ProcessorOutput {
            processor_id,
            port: mondrian_timeline::AudioProcessorOutputPort::Main,
        },
        AudioRouteDestination::Output(output),
    ));
    Ok(())
}

#[test]
#[ignore = "professional 4K HEVC Main10 hardware playback gate; requires real media and GPU"]
fn preview_media_professional_4k_hevc_main10_hardware_playback_gate() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let video_path =
        std::env::var_os("MONDRIAN_PREVIEW_PROFESSIONAL_4K_HEVC_MAIN10_MEDIA_PATH")
            .map(std::path::PathBuf::from)
            .context(
                "MONDRIAN_PREVIEW_PROFESSIONAL_4K_HEVC_MAIN10_MEDIA_PATH is required; this gate never skips",
            )?;
    run_external_continuous_playback_gate(
        video_path,
        ExternalPlaybackQualification::ProfessionalLongRun,
        PlaybackProbeLayers::Single,
    )
}

#[test]
#[ignore = "short production Main10 demux cancellation/recovery qualification; requires real media and GPU"]
fn preview_media_professional_4k_hevc_main10_isolated_demux_qualification_gate(
) -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let video_path =
        std::env::var_os("MONDRIAN_PREVIEW_PROFESSIONAL_4K_HEVC_MAIN10_MEDIA_PATH")
            .map(PathBuf::from)
            .context(
                "MONDRIAN_PREVIEW_PROFESSIONAL_4K_HEVC_MAIN10_MEDIA_PATH is required; this gate never skips",
            )?;
    run_external_isolated_demux_qualification_gate(video_path)
}

fn run_external_isolated_demux_qualification_gate(video_path: PathBuf) -> anyhow::Result<()> {
    anyhow::ensure!(
        video_path.exists(),
        "qualification media path does not exist: {}",
        video_path.display()
    );
    let media_info = probe_external_preview_media_info(&video_path)?;
    let media_probe = PreviewPlaybackMediaProbeReport::from_media_info(&media_info)?;
    let frame_interval_ns = media_probe.frame_interval_ns()?;
    let sequence_frame_count = professional_min_frame_count(&media_probe)?;
    media_probe.ensure_observation_coverage(sequence_frame_count, frame_interval_ns)?;
    const QUALIFICATION_PLAYBACK_FRAMES: usize = 25;
    const QUALIFICATION_SEEK_PROBES: usize = 4;
    let playback_threshold_ms = (QUALIFICATION_PLAYBACK_FRAMES as u128)
        .saturating_mul(u128::from(frame_interval_ns))
        .saturating_add(999_999)
        .saturating_div(1_000_000)
        .saturating_add(30_000);
    let ready_timeout = Duration::from_millis(PROFESSIONAL_READY_TIMEOUT_MS);
    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir =
        std::env::temp_dir().join(format!("mondrian_preview_main10_qualification_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let result = run_preview_media_continuous_playback_probe(
        &root_dir,
        &video_path,
        Some(media_info),
        PreviewMediaPlaybackProbeConfig {
            scenario: "preview_media_professional_4k_hevc_main10_isolated_demux_qualification",
            frame_count: QUALIFICATION_PLAYBACK_FRAMES,
            sequence_frame_count,
            frame_interval_ns,
            playback_threshold_ms,
            gpu_candidate_threshold_ms: PROFESSIONAL_GPU_CANDIDATE_LIMIT_MS,
            decode_slow_frame_budget_us: PROFESSIONAL_PLAYBACK_DECODE_P95_LIMIT_US,
            ready_timeout,
            seek_probe_count: QUALIFICATION_SEEK_PROBES,
            seek_threshold_per_settled_ms: 1_000,
            resume_probe_frames: 12,
            resize_probe_frames: 8,
            layers: PlaybackProbeLayers::Single,
            probe_cancellation_recovery: true,
            native_video_gpu_timing: PreviewNativeVideoGpuTimingPolicy::Disabled,
            absolute_deadline: None,
            authored_output: PreviewMediaAuthoredOutput::SourceFull,
            gpu_extent_requirement: PreviewGpuExtentRequirement::AuthoredFull,
        },
    );
    let _ = fs::remove_dir_all(&root_dir);
    let mut report = result?;
    let cancellation_recovery = report
        .cancellation_recovery_probe
        .context("short Main10 qualification omitted cancellation-recovery evidence")?;
    let runtime_evidence = professional_runtime_acceptance_evidence(
        &report.continuous_preview_diagnostics,
        &report.preview_diagnostics,
    );
    let qualification = evaluate_playback_qualification(PreviewPlaybackQualificationObservation {
        media: &report.media_probe,
        required_source_frames: sequence_frame_count,
        frame_interval_ns: report.frame_interval_ns,
        rendered_decode_execution: professional_presented_decode_evidence(
            report.headless_gpu.published_rendered_decode_execution,
        ),
        viewer_fallback_count: report.headless_gpu.fallback_count,
        viewer_fallback_reasons: &report.headless_gpu.fallback_reasons,
        playback_evidence: &report.playback_evidence,
        preview_diagnostics: &runtime_evidence,
        cancellation_recovery,
    });
    let qualification_passed = qualification.passed;
    report.qualification_media_gates = Some(qualification);
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;
    anyhow::ensure!(
        qualification_passed,
        "short Main10 production qualification failed; report: {report_json}"
    );
    Ok(())
}

#[test]
#[ignore = "accelerated native-surface endurance probe; requires real media and GPU"]
fn preview_media_external_accelerated_native_surface_endurance_probe() -> anyhow::Result<()> {
    let _guard = perf_lock().lock().expect("perf lock poisoned");
    let video_path = std::env::var_os("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH")
        .map(PathBuf::from)
        .context("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_MEDIA_PATH is required")?;
    anyhow::ensure!(
        video_path.exists(),
        "external playback media path does not exist: {}",
        video_path.display()
    );
    let frame_count = env_usize_clamped(
        "MONDRIAN_PREVIEW_ACCELERATED_ENDURANCE_FRAMES",
        20_000,
        1,
        100_000,
    );
    let start_frame = env_usize_clamped(
        "MONDRIAN_PREVIEW_ACCELERATED_ENDURANCE_START_FRAME",
        0,
        0,
        1_000_000,
    );
    let seek_probe_count = env_usize_clamped(
        "MONDRIAN_PREVIEW_ACCELERATED_ENDURANCE_SEEK_PROBES",
        0,
        0,
        200,
    );
    let sequence_frame_count = start_frame.saturating_add(frame_count).saturating_add(2);
    let media_info = probe_external_preview_media_info(&video_path)?;
    let media_probe = PreviewPlaybackMediaProbeReport::from_media_info(&media_info)?;
    let frame_interval = Duration::from_nanos(media_probe.frame_interval_ns()?);
    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir =
        std::env::temp_dir().join(format!("mondrian_preview_accelerated_endurance_{uniq}"));
    fs::create_dir_all(&root_dir)?;
    let state = build_preview_media_perf_state_with_media_info(
        &root_dir,
        &video_path,
        Some(media_info),
        sequence_frame_count,
    )?;
    let (state, preview_service) = create_perf_preview(state)?;
    let result = run_with_perf_gpu_factory(
        state,
        vec![preview_service],
        HeadlessViewerGpuAdapter::new,
        |state, previews, gpu| {
            let preview_service = &previews[0];
            let gpu_adapter = gpu.context("created accelerated endurance GPU owner")?;
            install_perf_timeline_render_cache(
                preview_service,
                &root_dir.join("accelerated-render-cache"),
            )?;
            let decode_execution_journal = PreviewDecodeExecutionJournal::start_from_env(
                preview_service.decode_execution_watch(),
                "preview_media_external_accelerated_native_surface_endurance",
            )?;
            configure_headless_gpu_decode_admission(preview_service, gpu_adapter)?;
            let mut gpu_summary = HeadlessViewerGpuExecutionSummary {
                adapter: Some(gpu_adapter.adapter_info().clone()),
                ..HeadlessViewerGpuExecutionSummary::default()
            };

            state.seek(start_frame as i64)?;
            wait_for_headless_gpu_ready(
                preview_service,
                state,
                gpu_adapter,
                &mut gpu_summary,
                Duration::from_secs(30),
            )?;
            state.play()?;
            wait_for_headless_gpu_ready(
                preview_service,
                state,
                gpu_adapter,
                &mut gpu_summary,
                Duration::from_secs(30),
            )?;
            wait_for_headless_playback_preroll(
                preview_service,
                state,
                gpu_adapter,
                &mut gpu_summary,
                Duration::from_secs(30),
            )?;

            let mut next_frame_at = Instant::now()
                .checked_add(frame_interval)
                .context("derive first accelerated playback boundary")?;
            for _ in 0..frame_count {
                if let Some(remaining) = next_frame_at.checked_duration_since(Instant::now()) {
                    std::thread::sleep(remaining);
                }
                state.advance_playback_clock_at(Instant::now());
                wait_for_headless_gpu_ready(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut gpu_summary,
                    Duration::from_secs(30),
                )?;
                next_frame_at = next_frame_at
                    .checked_add(frame_interval)
                    .context("advance accelerated playback boundary")?;
            }

            state.pause()?;
            wait_for_headless_gpu_ready(
                preview_service,
                state,
                gpu_adapter,
                &mut gpu_summary,
                Duration::from_secs(30),
            )?;
            if seek_probe_count > 0 {
                run_headless_cross_region_seeks(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut gpu_summary,
                    sequence_frame_count,
                    seek_probe_count,
                    Duration::from_secs(30),
                )?;
            }
            settle_headless_preview_and_release_transport_media(
                preview_service,
                state,
                gpu_adapter,
                &mut gpu_summary,
                Duration::from_secs(30),
            )?;
            let native_release_deadline =
                HeadlessGpuCompletionDeadline::after(Instant::now(), Duration::from_secs(30))?;
            let native_import_sources_after_release =
                gpu_adapter.retire_released_native_import_sources(native_release_deadline)?;
            let diagnostics = preview_service.diagnostics();
            let frame_store = diagnostics.frame_store;
            let only_current_protection_remains = frame_store.media_aggregate_entries
                == frame_store.protected_media_entries
                && frame_store.media_aggregate_reserved_bytes == frame_store.protected_media_bytes
                && frame_store.media_aggregate_resource_units
                    == frame_store.protected_media_resource_units;
            anyhow::ensure!(
                diagnostics.worker_queue.in_flight_jobs == 0,
                "accelerated endurance left Preview decode work in flight: {diagnostics:?}"
            );
            anyhow::ensure!(
                frame_store.media_entries == 0
                    && frame_store.current_media_overflow_entries == 0
                    && frame_store.media_work_reservations == 0,
                "accelerated endurance left decoded payload or work residency: {frame_store:?}"
            );
            anyhow::ensure!(
                only_current_protection_remains,
                "accelerated endurance retained media charges outside the exact current-output protection: {frame_store:?}"
            );
            anyhow::ensure!(
                native_import_sources_after_release == 0,
                "accelerated endurance left {native_import_sources_after_release} renderer native-import sources resident after the explicit release boundary"
            );
            let report = serde_json::json!({
                "scenario": "preview_media_external_accelerated_native_surface_endurance",
                "start_frame": start_frame,
                "frames": frame_count,
                "seek_probes": seek_probe_count,
                "decode_successes": diagnostics.decode_successes,
                "playback_decode_frames": diagnostics.decode_playback_cursor_frames,
                "external_frames_registered": diagnostics.gpu_preview_external_frames_registered,
                "media_cache_evictions": diagnostics.frame_store.media_evictions,
                "native_import_retained_sources_peak": gpu_summary.native_import_retained_sources_peak,
                "native_import_sources_after_release": native_import_sources_after_release,
                "retained_current_protection_units": frame_store.protected_media_resource_units,
            });
            if let Some(journal) = decode_execution_journal {
                journal.finish()?;
            }
            Ok(report)
        },
    );
    let _ = fs::remove_dir_all(&root_dir);
    let (mut report, closure) = result?;
    report["owner_closure"] = serde_json::to_value(closure)?;
    println!("MONDRIAN_PERF_JSON={report}");
    Ok(())
}

fn run_external_continuous_playback_gate(
    video_path: PathBuf,
    qualification: ExternalPlaybackQualification,
    layers: PlaybackProbeLayers,
) -> anyhow::Result<()> {
    let video_layer_count = layers.count();
    anyhow::ensure!(
        !matches!(
            qualification,
            ExternalPlaybackQualification::SealedRealtime4k60
        ) || layers == PlaybackProbeLayers::Dual,
        "sealed realtime 4K60 gate requires exactly two video layers"
    );
    anyhow::ensure!(
        video_path.exists(),
        "external playback media path does not exist: {}",
        video_path.display()
    );

    let professional = qualification.is_professional();
    let sealed = qualification.is_sealed();
    let soak = qualification == ExternalPlaybackQualification::DevelopmentSoak;
    const SOAK_DURATION: Duration = Duration::from_secs(2 * 60 * 60);

    let media_info = probe_external_preview_media_info(&video_path)?;
    if matches!(
        qualification,
        ExternalPlaybackQualification::SealedRealtime4k60
    ) {
        ensure_sealed_realtime_4k60_media(&media_info)?;
    }
    let media_probe = PreviewPlaybackMediaProbeReport::from_media_info(&media_info)?;
    let professional_min_frames = professional
        .then(|| professional_min_frame_count(&media_probe))
        .transpose()?
        .unwrap_or(8);
    let default_frame_count = if professional {
        professional_min_frames
    } else {
        60
    };
    let max_frame_count = if professional {
        professional_min_frames.saturating_mul(2).max(professional_min_frames)
    } else {
        1_800
    };
    let probed_frame_interval_ns = media_probe.frame_interval_ns()?;
    let frame_count = if soak {
        // The last observation is terminal. Include a full extra interval
        // so rounding the source rate cannot shorten the two-hour window.
        usize::try_from(SOAK_DURATION.as_nanos().div_ceil(u128::from(probed_frame_interval_ns)))?
            .checked_add(2)
            .context("soak frame count overflow")?
    } else if matches!(
        qualification,
        ExternalPlaybackQualification::SealedRealtime4k60
    ) {
        SEALED_REALTIME_4K60_FRAME_COUNT
    } else {
        env_usize_clamped(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_FRAMES",
            default_frame_count,
            professional_min_frames,
            max_frame_count,
        )
    };
    let frame_interval_ns = if sealed || soak {
        probed_frame_interval_ns
    } else {
        std::env::var("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_FRAME_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value > 0)
            .map(|milliseconds| milliseconds.saturating_mul(1_000_000))
            .unwrap_or(probed_frame_interval_ns)
    };
    if sealed || soak {
        media_probe.ensure_observation_coverage(frame_count, frame_interval_ns)?;
    }
    let default_playback_threshold_ms = if professional {
        professional_playback_case_budget_ms(frame_count, frame_interval_ns)
    } else {
        (frame_count as u128)
            .saturating_mul(u128::from(frame_interval_ns))
            .saturating_add(999_999)
            .saturating_div(1_000_000)
            .saturating_add(5_000)
    };
    let playback_threshold_ms = if sealed {
        default_playback_threshold_ms
    } else {
        env_u128(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_WINDOW_MS",
            default_playback_threshold_ms,
        )
    };
    let gpu_candidate_threshold_ms = if professional {
        PROFESSIONAL_GPU_CANDIDATE_LIMIT_MS
    } else if sealed {
        2_000
    } else {
        env_u128("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_GPU_CANDIDATE_MS", 2_000)
    };
    let ready_timeout = Duration::from_millis(if professional {
        PROFESSIONAL_READY_TIMEOUT_MS
    } else if sealed {
        SEALED_REALTIME_4K60_READY_TIMEOUT_MS
    } else {
        env_u128(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_READY_TIMEOUT_MS",
            30_000,
        ) as u64
    });
    let default_overall_timeout_ms = if professional {
        u128::from(PROFESSIONAL_TOTAL_TIMEOUT_MS)
    } else {
        180_000
    };
    let overall_timeout = Duration::from_millis(if soak {
        u64::try_from(SOAK_DURATION.as_millis())? + 180_000
    } else if professional {
        PROFESSIONAL_TOTAL_TIMEOUT_MS
    } else if sealed {
        SEALED_REALTIME_4K60_TOTAL_TIMEOUT_MS
    } else {
        env_u128(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_TOTAL_TIMEOUT_MS",
            default_overall_timeout_ms,
        ) as u64
    });
    let playback_p95_limit_us = if professional {
        PROFESSIONAL_PLAYBACK_DECODE_P95_LIMIT_US
    } else if sealed {
        SEALED_REALTIME_4K60_DECODE_P95_LIMIT_US
    } else {
        env_u64("MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_P95_US", 60_000)
    };
    let playback_queue_wait_p95_limit_us = if professional {
        PROFESSIONAL_PLAYBACK_QUEUE_WAIT_P95_LIMIT_US
    } else if sealed {
        SEALED_REALTIME_4K60_QUEUE_WAIT_P95_LIMIT_US
    } else {
        env_u64(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_QUEUE_WAIT_P95_US",
            10_000,
        )
    };
    let min_visible_percent = if professional {
        PROFESSIONAL_MIN_VISIBLE_PERCENT
    } else if sealed {
        95
    } else {
        env_usize_clamped(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_VISIBLE_PERCENT",
            95,
            1,
            100,
        )
    };
    let min_ready_basis_points = if professional {
        PROFESSIONAL_MIN_READY_BASIS_POINTS
    } else if sealed {
        9_950
    } else {
        env_usize_clamped(
            "MONDRIAN_PREVIEW_EXTERNAL_PLAYBACK_READY_BASIS_POINTS",
            9_950,
            1,
            10_000,
        )
    };

    let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root_dir = std::env::temp_dir().join(format!("mondrian_preview_external_playback_{uniq}"));
    fs::create_dir_all(&root_dir)?;

    let deadline = Instant::now() + overall_timeout;
    let scenario = if soak {
        "preview_media_external_two_hour_soak"
    } else if professional {
        "preview_media_professional_4k_hevc_main10_hardware_playback"
    } else if matches!(
        qualification,
        ExternalPlaybackQualification::SealedRealtime4k60
    ) {
        "preview_media_realtime_4k60_dual_video"
    } else if layers == PlaybackProbeLayers::DualWithEffects {
        "preview_media_external_dual_effects_playback"
    } else if video_layer_count == 2 {
        "preview_media_external_dual_video_playback"
    } else {
        "preview_media_external_continuous_playback"
    };
    let seek_probe_count = if professional {
        PROFESSIONAL_MIN_WARM_SEEKS.saturating_add(PROFESSIONAL_MIN_ACCURATE_SEEKS) as usize
    } else if sealed {
        SEALED_REALTIME_4K60_SEEK_PROBES
    } else if video_layer_count == 2 {
        std::env::var("MONDRIAN_PREVIEW_EXTERNAL_SEEK_PROBES")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(8)
            .min(200)
    } else {
        std::env::var("MONDRIAN_PREVIEW_EXTERNAL_SEEK_PROBES")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or_default()
            .min(200)
    };
    let seek_threshold_per_settled_ms = if professional {
        1_000
    } else if sealed {
        3_000
    } else {
        env_u128("MONDRIAN_PREVIEW_EXTERNAL_SEEK_MS", 3_000)
    };
    let resume_probe_frames = if seek_probe_count == 0 {
        0
    } else if sealed {
        12
    } else {
        env_usize_clamped("MONDRIAN_PREVIEW_EXTERNAL_RESUME_FRAMES", 12, 4, 60)
    };
    let source_frame_count = media_info
        .primary_video()
        .and_then(|video| video.total_frames)
        .and_then(|frames| usize::try_from(frames).ok())
        .map(|frames| frames.saturating_sub((video_layer_count - 1) as usize));
    let default_sequence_frame_count = default_external_playback_sequence_frame_count(
        frame_count,
        ready_timeout,
        frame_interval_ns,
        source_frame_count,
    );
    let sequence_frame_count = if sealed || soak {
        default_sequence_frame_count
    } else {
        env_usize_clamped(
            "MONDRIAN_PREVIEW_EXTERNAL_TIMELINE_FRAMES",
            default_sequence_frame_count,
            frame_count,
            200_000,
        )
    };
    let native_import_timing_requested = sealed
        || std::env::var("MONDRIAN_PREVIEW_EXTERNAL_NATIVE_IMPORT_TIMING").as_deref() == Ok("1");
    let result = run_preview_media_continuous_playback_probe(
        &root_dir,
        &video_path,
        Some(media_info),
        PreviewMediaPlaybackProbeConfig {
            scenario,
            frame_count,
            sequence_frame_count,
            frame_interval_ns,
            playback_threshold_ms,
            gpu_candidate_threshold_ms,
            decode_slow_frame_budget_us: playback_p95_limit_us,
            ready_timeout,
            seek_probe_count,
            seek_threshold_per_settled_ms,
            resume_probe_frames,
            resize_probe_frames: if seek_probe_count == 0 { 0 } else { 8 },
            layers,
            probe_cancellation_recovery: professional,
            native_video_gpu_timing: if native_import_timing_requested {
                PreviewNativeVideoGpuTimingPolicy::Strict {
                    observation_capacity:
                        professional_native_video_gpu_timing_observation_capacity(
                            frame_count,
                            seek_probe_count,
                        )?,
                    ring_capacity: NATIVE_VIDEO_IMPORT_GPU_TIMING_MAX_CAPACITY,
                }
            } else {
                PreviewNativeVideoGpuTimingPolicy::Disabled
            },
            absolute_deadline: Some(deadline),
            authored_output: PreviewMediaAuthoredOutput::SourceFull,
            gpu_extent_requirement: if sealed {
                PreviewGpuExtentRequirement::AuthoredFull
            } else {
                PreviewGpuExtentRequirement::ProductionSelected
            },
        },
    );
    let _ = fs::remove_dir_all(&root_dir);

    anyhow::ensure!(
        Instant::now() <= deadline,
        "external playback smoke exceeded total timeout {:?}",
        overall_timeout
    );
    let mut report = result?;
    let mut real_media_gates = evaluate_external_playback_gates(
        &report.readiness,
        &report.headless_gpu,
        report.frames,
        report.frame_interval_ns.saturating_add(999) / 1_000,
        &report.preview_decode_report,
        &report.continuous_preview_diagnostics,
        &report.continuous_playback_window.playback,
        playback_p95_limit_us,
        playback_queue_wait_p95_limit_us,
        min_visible_percent,
        min_ready_basis_points,
    );
    let continuous_window =
        evaluate_continuous_playback_window(&report.continuous_playback_window, &report.readiness);
    real_media_gates.failures.extend(continuous_window.failures.iter().copied());
    real_media_gates.passed &= continuous_window.passed;
    real_media_gates.continuous_window = Some(continuous_window);
    report.real_media_gates = Some(real_media_gates);
    if professional {
        let playback_decode = report
            .preview_decode_report
            .summary
            .as_ref()
            .map(|summary| summary.access_mode_profiles.playback_cursor)
            .unwrap_or_default();
        let runtime_evidence = professional_runtime_acceptance_evidence(
            &report.continuous_preview_diagnostics,
            &report.preview_diagnostics,
        );
        report.professional_media_gates = Some(evaluate_professional_playback(
            ProfessionalPlaybackObservation {
                media: &report.media_probe,
                rendered_decode_execution: professional_presented_decode_evidence(
                    report.headless_gpu.published_rendered_decode_execution,
                ),
                viewer_fallback_count: report.headless_gpu.fallback_count,
                viewer_fallback_reasons: &report.headless_gpu.fallback_reasons,
                playback_decode: professional_playback_decode_evidence(playback_decode),
                playback_evidence: &report.playback_evidence,
                continuous_playback_evidence: &report.continuous_playback_window.playback,
                continuous_playback_wall_duration_us: report
                    .continuous_playback_window
                    .wall_duration_us,
                preview_diagnostics: &runtime_evidence,
                process_memory: &report.process_memory_evidence,
                native_video_gpu_timing: &report.native_video_gpu_timing.evidence,
                frames: report.frames,
                frame_interval_ns: report.frame_interval_ns,
            },
        ));
    }
    let report_json = serde_json::to_string(&report)?;
    eprintln!("MONDRIAN_PERF_JSON={report_json}");
    write_report_if_needed(&report_json)?;

    if layers == PlaybackProbeLayers::DualWithEffects {
        let rendered = u64::try_from(report.headless_gpu.rendered_frames)?;
        let composite = &report.headless_gpu.compositing_diagnostics;
        anyhow::ensure!(
            rendered > 0
                && composite.spatial_effect_layers == 2 * rendered
                && composite.spatial_effect_passes == 2 * rendered
                && composite.spatial_point_stages == 4 * rendered,
            "both effect chains must execute on every rendered output: rendered={rendered}, composite={composite:?}"
        );
    }
    if soak {
        anyhow::ensure!(
            Duration::from_micros(report.continuous_playback_window.wall_duration_us)
                >= SOAK_DURATION,
            "two-hour preview soak ended before the minimum wall duration"
        );
    }
    if native_import_timing_requested {
        let timing = &report.native_video_gpu_timing;
        let evidence = &timing.evidence;
        let mut failures = Vec::new();
        evaluate_professional_native_video_gpu_timing(evidence, &mut failures);
        anyhow::ensure!(
            failures.is_empty()
                && timing.yuv_decode_marker_bracket.samples == evidence.renderer_submitted_imports
                && timing.yuv_decode_marker_bracket.p95_us > 0,
            "native-import GPU timestamp coverage incomplete: {failures:?}; marker_samples={}, renderer_submitted={}",
            timing.yuv_decode_marker_bracket.samples,
            evidence.renderer_submitted_imports,
        );
    }

    let failed_cases: Vec<_> =
        report.cases.iter().filter(|case| !case.passed).map(|case| case.case).collect();
    if !failed_cases.is_empty() {
        anyhow::bail!(
            "preview media external continuous playback smoke failed: {:?}; report: {}",
            failed_cases,
            report_json
        );
    }
    if report.preview_color_report.verdict == PreviewColorHealthVerdict::Fail {
        anyhow::bail!("preview media external playback color report failed: {report_json}");
    }
    if !report.decode_failure_codes.is_empty() {
        anyhow::bail!(
            "preview media external continuous playback decode report failed: {:?}; report: {}",
            report.decode_failure_codes,
            report_json
        );
    }
    if !report.render_failure_codes.is_empty() {
        anyhow::bail!(
            "preview media external continuous playback render report failed: {:?}; report: {}",
            report.render_failure_codes,
            report_json
        );
    }
    if let Some(gates) = &report.real_media_gates
        && !gates.passed
    {
        anyhow::bail!(
            "preview media external continuous playback real-media gates failed: {:?}; report: {}",
            gates.failures,
            report_json
        );
    }
    if let Some(gates) = &report.professional_media_gates
        && !gates.passed
    {
        anyhow::bail!(
            "professional 4K HEVC Main10 hardware playback gates failed: {:?}; report: {}",
            gates.failures,
            report_json
        );
    }

    Ok(())
}

fn default_external_playback_sequence_frame_count(
    observation_frames: usize,
    ready_timeout: Duration,
    frame_interval_ns: u64,
    exact_source_frames: Option<usize>,
) -> usize {
    let observation_with_startup_headroom = observation_frames
        .saturating_add(startup_headroom_frames(ready_timeout, frame_interval_ns));
    match exact_source_frames {
        Some(source_frames) => observation_with_startup_headroom.min(source_frames),
        None => observation_frames,
    }
}

fn evaluate_external_playback_gates(
    readiness: &PreviewReadinessCounts,
    headless_gpu: &HeadlessViewerGpuExecutionSummary,
    frames: usize,
    gpu_execution_p95_limit_us: u64,
    decode_report: &PreviewDecodePerformanceReport,
    preview_diagnostics: &PreviewDiagnostics,
    playback_evidence: &PlaybackEvidenceReport,
    playback_decode_p95_limit_us: u64,
    playback_queue_wait_p95_limit_us: u64,
    min_visible_percent: usize,
    min_ready_basis_points: usize,
) -> PreviewExternalPlaybackGateReport {
    let playback_decode_p95_observed = decode_check_observed(
        decode_report,
        "preview_decode_playback_cursor_forward_steady_p95_worker_execution_us",
    );
    let playback_queue_wait_check = decode_check_observed(
        decode_report,
        "preview_decode_playback_cursor_queue_wait_p95_us",
    );
    let playback_decode_p95_observed_us = playback_decode_p95_observed.unwrap_or_default();
    let playback_queue_wait_p95_observed_us = playback_queue_wait_check.unwrap_or_default();
    let visible_frames = readiness.ready.saturating_add(readiness.stale);
    let min_visible_frames = frames.saturating_mul(min_visible_percent).saturating_add(99) / 100;
    let min_ready_frames =
        frames.saturating_mul(min_ready_basis_points).saturating_add(9_999) / 10_000;
    let ready_frames =
        if let Some(coverage) = headless_gpu.window_presented_unique_frame_completions {
            coverage
        } else if playback_evidence.demand_count > 0 {
            // The Viewer publication is the final authority for whether an exact
            // current frame became visible. A Frame Demand may be superseded at a
            // clock boundary after its GPU output was already published, so the
            // Engine delivery ledger alone can under-count exact presentation.
            // Keep both independently gated below and use their union's lower-cost
            // cardinality here: both ledgers de-duplicate by epoch/frame.
            usize::try_from(playback_evidence.deliveries.ready)
                .unwrap_or(usize::MAX)
                .max(headless_gpu.presented_unique_frame_completions)
        } else {
            // Deterministic unit fixtures without an Engine event stream retain
            // the direct readiness observation as their evidence source.
            readiness.ready
        };
    let ready_basis_points = ready_frames.saturating_mul(10_000) / frames.max(1);
    let playback_decode_profile = preview_diagnostics.decode_access_mode_profiles.playback_cursor;
    let playback_temporal_approximation_frames =
        playback_decode_profile.temporal_approximation_frames;
    let playback_temporal_mismatch_failures = playback_decode_profile.temporal_mismatch_failures;
    let max_clock_skipped_intermediate_frames = (frames / 1_000) as u64;
    let clock_skipped_intermediate_frames =
        playback_evidence.clock_frame_advances.skipped_intermediate_frames;
    let mut failures = Vec::new();
    if playback_decode_p95_observed
        .is_none_or(|observed| observed == 0 || observed > playback_decode_p95_limit_us)
    {
        failures.push("playback_decode_p95");
    }
    if playback_queue_wait_check.is_none()
        || playback_queue_wait_p95_observed_us > playback_queue_wait_p95_limit_us
    {
        failures.push("playback_queue_wait_p95");
    }
    if visible_frames < min_visible_frames {
        failures.push("visible_frame_ratio");
    }
    if ready_frames < min_ready_frames {
        failures.push("current_ready_ratio");
    }
    if headless_gpu.rendered_frames == 0 {
        failures.push("viewer_gpu_execution_missing");
    }
    let classified_rendered_frames = headless_gpu
        .published_rendered_frames
        .saturating_add(headless_gpu.prepared_successor_frames)
        .saturating_add(headless_gpu.released_rendered_frames)
        .saturating_add(headless_gpu.terminal_rejected_rendered_frames);
    if classified_rendered_frames != headless_gpu.rendered_frames {
        failures.push("viewer_gpu_execution_classification");
    }
    if headless_gpu
        .window_presented_unique_frame_completions
        .unwrap_or(headless_gpu.presented_unique_frame_completions)
        < min_ready_frames
    {
        failures.push("viewer_gpu_publication_coverage");
    }
    if headless_gpu.gpu_completion_observed_frames != headless_gpu.rendered_frames {
        failures.push("viewer_gpu_completion_coverage");
    }
    if headless_gpu.stage_diagnostics.readback_stages > 0 {
        failures.push("viewer_gpu_readback");
    }
    if headless_gpu.stage_diagnostics.gpu_blockers > 0 {
        failures.push("viewer_gpu_blockers");
    }
    if headless_gpu.missing_gpu_timestamp_frames > 0
        || headless_gpu.unmatched_gpu_timestamp_samples > 0
        || headless_gpu.duplicate_gpu_timestamp_samples > 0
        || headless_gpu.duplicate_gpu_timestamp_ownership > 0
        || headless_gpu.duplicate_expected_gpu_timestamp_tokens > 0
        || headless_gpu.gpu_duration_samples_us.len() != headless_gpu.rendered_frames
    {
        failures.push("viewer_gpu_timestamp_coverage");
    }
    let gpu_execution_p95_observed_us = headless_gpu.p95_duration_us();
    if gpu_execution_p95_observed_us == 0
        || gpu_execution_p95_observed_us > gpu_execution_p95_limit_us
    {
        failures.push("viewer_gpu_execution_p95");
    }
    let delivery_phase_error_p95_limit_us = 20_000;
    let delivery_phase = playback_evidence.delivery_phase_error;
    if delivery_phase.audio_device.proven_error.p95_us > delivery_phase_error_p95_limit_us
        || delivery_phase.synthetic.proven_error.p95_us > delivery_phase_error_p95_limit_us
        || delivery_phase.unproven_presentable > 0
    {
        failures.push("delivery_phase_error");
    }
    if playback_evidence.audio_underrun_recoveries > 0 {
        failures.push("audio_underrun_recovery");
    }
    if playback_temporal_approximation_frames > 0 {
        failures.push("playback_temporal_approximation");
    }
    if playback_temporal_mismatch_failures > 0 {
        failures.push("playback_temporal_mismatch");
    }
    if clock_skipped_intermediate_frames > max_clock_skipped_intermediate_frames {
        failures.push("clock_skipped_intermediate_frames");
    }
    let frame_store = preview_diagnostics.frame_store;
    let cpu_frame_store_within_budget = frame_store.optional_media_cache_within_policy()
        && frame_store.media_aggregate_within_hard_grant()
        && frame_store.media_high_water_within_hard_grant()
        && frame_store.viewer_residency_within_policy();
    if !cpu_frame_store_within_budget {
        failures.push("cpu_frame_store_budget");
    }
    let decoder_resource_store_within_budget = frame_store.media_resource_units
        <= frame_store.media_resource_unit_budget
        && frame_store.media_aggregate_resource_units
            <= frame_store.media_aggregate_hard_resource_unit_limit
        && frame_store.media_aggregate_resource_unit_high_water
            <= frame_store.media_aggregate_hard_resource_unit_limit
        && frame_store.media_current_working_set_resource_unit_high_water
            <= frame_store.current_media_working_set_resource_unit_limit
        && !frame_store.media_capacity_overcommitted
        && !frame_store.media_current_working_set_overcommitted
        && frame_store.media_capacity_overcommit_events == 0
        && frame_store.media_current_working_set_overcommit_events == 0;
    if !decoder_resource_store_within_budget {
        failures.push("decoder_resource_store_budget");
    }
    let cpu_frame_store_oversize_rejections = frame_store.oversize_rejections();
    if cpu_frame_store_oversize_rejections > 0 {
        failures.push("cpu_frame_store_oversize_rejection");
    }

    PreviewExternalPlaybackGateReport {
        enabled: true,
        continuous_window: None,
        playback_decode_p95_limit_us,
        playback_decode_p95_observed_us,
        playback_queue_wait_p95_limit_us,
        playback_queue_wait_p95_observed_us,
        min_visible_frames,
        visible_frames,
        min_ready_frames,
        ready_frames,
        min_ready_basis_points,
        ready_basis_points,
        gpu_rendered_frames: headless_gpu.rendered_frames,
        gpu_completion_observed_frames: headless_gpu.gpu_completion_observed_frames,
        gpu_published_rendered_frames: headless_gpu.published_rendered_frames,
        gpu_prepared_successor_frames: headless_gpu.prepared_successor_frames,
        gpu_released_rendered_frames: headless_gpu.released_rendered_frames,
        gpu_terminal_rejected_rendered_frames: headless_gpu.terminal_rejected_rendered_frames,
        gpu_late_rejected_rendered_frames: headless_gpu.late_rejected_rendered_frames,
        gpu_published_cached_output_observations: headless_gpu.published_cached_output_observations,
        gpu_released_cached_frames: headless_gpu.released_cached_frames,
        gpu_terminal_rejected_cached_frames: headless_gpu.terminal_rejected_cached_frames,
        gpu_late_rejected_cached_frames: headless_gpu.late_rejected_cached_frames,
        gpu_published_output_observations: headless_gpu.published_output_observations,
        gpu_presented_demand_completions: headless_gpu.presented_demand_completions,
        gpu_presented_unique_frame_completions: headless_gpu.presented_unique_frame_completions,
        gpu_timestamped_frames: headless_gpu.gpu_duration_samples_us.len(),
        gpu_missing_timestamp_frames: headless_gpu.missing_gpu_timestamp_frames,
        gpu_timestamp_coverage_errors: headless_gpu.gpu_timestamp_coverage_errors.clone(),
        gpu_discarded_timestamp_frames: headless_gpu.discarded_gpu_timestamp_frames,
        gpu_execution_p95_limit_us,
        gpu_execution_p95_observed_us,
        gpu_stage_p95_us: headless_gpu.p95_gpu_stages(),
        gpu_record_submit_p95_us: headless_gpu.p95_record_submit_us(),
        gpu_completion_wait_p95_us: headless_gpu.p95_completion_wait_us(),
        gpu_wall_duration_p95_us: headless_gpu.p95_wall_duration_us(),
        gpu_cpu_stage_p95_us: headless_gpu.p95_cpu_stages(),
        gpu_readback_stages: headless_gpu.stage_diagnostics.readback_stages,
        gpu_blockers: headless_gpu.stage_diagnostics.gpu_blockers,
        gpu_fallback_count: headless_gpu.fallback_count,
        delivery_phase_error_p95_limit_us,
        audio_device_delivery_phase: delivery_phase.audio_device,
        synthetic_delivery_phase: delivery_phase.synthetic,
        unproven_presentable_deliveries: delivery_phase.unproven_presentable,
        phase_not_applicable_deliveries: delivery_phase.phase_not_applicable,
        audio_underrun_recoveries: playback_evidence.audio_underrun_recoveries,
        playback_temporal_approximation_frames,
        playback_temporal_mismatch_failures,
        clock_advanced_frames: playback_evidence.clock_frame_advances.advanced_frames,
        max_clock_skipped_intermediate_frames,
        clock_skipped_intermediate_frames,
        evicted_playback_evidence_events: playback_evidence.evicted_event_count,
        cpu_frame_store_within_budget,
        decoder_resource_store_within_budget,
        cpu_frame_store_oversize_rejections,
        passed: failures.is_empty(),
        failures,
    }
}

fn professional_presented_decode_evidence(
    summary: PreviewDecodeExecutionSummary,
) -> PresentedDecodeExecutionEvidence {
    PresentedDecodeExecutionEvidence {
        media_layers: summary.media_layers,
        software_cpu_layers: summary.software_cpu_layers,
        unobserved_hardware_layers: summary.unobserved_hardware_layers,
        hardware_cpu_transfer_layers: summary.hardware_cpu_transfer_layers,
        hardware_native_layers: summary.hardware_native_layers,
        p010_10_bit_hardware_layers: summary.p010_10_bit_hardware_layers,
    }
}

fn professional_playback_decode_evidence(
    profile: PreviewDecodeAccessModeProfile,
) -> PlaybackDecodeExecutionEvidence {
    PlaybackDecodeExecutionEvidence {
        hardware_decode_prefer_hardware_requested_frames: profile
            .hardware_decode_prefer_hardware_requested_frames,
        hardware_decode_prefer_gpu_requested_frames: profile
            .hardware_decode_prefer_gpu_requested_frames,
        hardware_decode_require_gpu_requested_frames: profile
            .hardware_decode_require_gpu_requested_frames,
        hardware_decode_cpu_not_requested_frames: profile.hardware_decode_cpu_not_requested_frames,
        hardware_decode_cpu_unavailable_frames: profile.hardware_decode_cpu_unavailable_frames,
        hardware_decode_backend_unavailable_frames: profile
            .hardware_decode_backend_unavailable_frames,
        hardware_decode_codec_unsupported_frames: profile.hardware_decode_codec_unsupported_frames,
        hardware_decode_device_context_unavailable_frames: profile
            .hardware_decode_device_context_unavailable_frames,
        hardware_decode_cpu_transfer_setup_failed_frames: profile
            .hardware_decode_cpu_transfer_setup_failed_frames,
        hardware_decode_cpu_transfer_decoder_open_failed_frames: profile
            .hardware_decode_cpu_transfer_decoder_open_failed_frames,
        hardware_decode_cpu_transfer_awaiting_frame_frames: profile
            .hardware_decode_cpu_transfer_awaiting_frame_frames,
        hardware_decode_backend_boundary_frames: profile.hardware_decode_backend_boundary_frames,
        hardware_decode_adapter_unavailable_frames: profile
            .hardware_decode_adapter_unavailable_frames,
    }
}

fn professional_runtime_acceptance_evidence(
    continuous: &PreviewDiagnostics,
    post_window: &PreviewDiagnostics,
) -> PreviewRuntimeAcceptanceEvidence {
    PreviewRuntimeAcceptanceEvidence {
        resource_policy_applications: continuous.resource_decision_applications,
        // All counters and high-water marks are cumulative for the Runtime
        // lifetime, while ownership and helper residency are instantaneous.
        // The final settled snapshot therefore preserves the continuous-window
        // evidence and is the only valid source for post-stress lifecycle
        // qualification.
        scheduler: post_window.scheduler,
        worker_queue: post_window.worker_queue,
        frame_store: post_window.frame_store,
        accurate_seek_temporal_approximation_frames: post_window
            .decode_access_mode_profiles
            .random_access_still
            .temporal_approximation_frames,
        decode_cancellation: post_window.decode_cancellation,
        decode_cancellation_checkpoints: post_window.decode_cancellation_checkpoints,
        decode_worker_execution: post_window.decode_worker_execution,
    }
}

#[test]
fn professional_runtime_evidence_attributes_resource_cadence_to_continuous_window() {
    let continuous = PreviewDiagnostics {
        resource_decision_applications: 45_000,
        ..PreviewDiagnostics::default()
    };
    let post_window = PreviewDiagnostics {
        resource_decision_applications: 45_123,
        ..PreviewDiagnostics::default()
    };

    let evidence = professional_runtime_acceptance_evidence(&continuous, &post_window);

    assert_eq!(evidence.resource_policy_applications, 45_000);
}

fn decode_check_observed(
    report: &PreviewDecodePerformanceReport,
    code: &'static str,
) -> Option<u64> {
    report
        .checks
        .iter()
        .find(|check| check.code == code)
        .map(|check| check.observed)
}

fn run_preview_media_continuous_playback_probe(
    root_dir: &Path,
    video_path: &Path,
    media_info: Option<MediaInfo>,
    config: PreviewMediaPlaybackProbeConfig,
) -> anyhow::Result<PreviewMediaPlaybackPerfReport> {
    anyhow::ensure!(
        config.resume_probe_frames == 0 || config.seek_probe_count > 0,
        "pause-seek-resume observations require at least one seek probe"
    );
    let media_info = match media_info {
        Some(media_info) => media_info,
        None => probe_media_info(video_path)
            .with_context(|| format!("probe playback media {}", video_path.display()))?,
    };
    let media_probe = PreviewPlaybackMediaProbeReport::from_media_info(&media_info)?;
    let source_video = media_info
        .primary_video()
        .context("continuous playback probe found no primary video")?;
    let source_resolution = Resolution {
        width: source_video.width,
        height: source_video.height,
    };
    let mut state = build_preview_media_perf_state_with_media_info(
        root_dir,
        video_path,
        Some(media_info),
        config.sequence_frame_count,
    )?;
    if config.layers.count() > 1 {
        let sequence_id = state
            .active_sequence_id()
            .context("multilayer playback probe has no active Sequence")?;
        state.commit_sequence_edit(
            sequence_id,
            "配置双视频轨播放探针",
            configure_preview_media_dual_video_layers,
        )?;
        if config.layers == PlaybackProbeLayers::DualWithEffects {
            configure_playback_probe_effects(&mut state, sequence_id)?;
        }
    }
    if config.authored_output == PreviewMediaAuthoredOutput::SourceFull {
        let sequence_id = state
            .active_sequence_id()
            .context("source-Full playback probe has no active Sequence")?;
        state.commit_sequence_edit(
            sequence_id,
            "配置源分辨率 Full 预览探针",
            |sequence| {
                configure_preview_media_authored_output(
                    sequence,
                    config.authored_output,
                    source_resolution,
                )
            },
        )?;
    }
    let authored_sequence = state
        .active_sequence()
        .context("continuous playback probe lost its active Sequence")?;
    let authored_resolution = authored_sequence.settings.resolution;
    let authored_resolution_scale = authored_sequence.settings.preview.resolution_scale;
    let authored_full_resolution = crate::app::preview_quality::preview_execution_resolution(
        authored_resolution,
        authored_resolution_scale,
        mondrian_playback::PreviewResolutionScale::Full,
    );
    let (mut report, owner_closure) = run_with_realtime_perf_gpu_factory(
        state,
        || {
            HeadlessViewerGpuAdapter::new_with_native_import_gpu_timing_policy_and_observation_capacity(
            config.native_video_gpu_timing.renderer_policy(),
            config.native_video_gpu_timing.observation_capacity(),
        )
        },
        |state, realtime| -> anyhow::Result<PreviewMediaPlaybackPerfReport> {
            {
                let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                apply_headless_gpu_resource_facts(preview_service, state, gpu_adapter)?;
            }
            let runtime_minimum_scale =
                state.execution_resource_decision().preview.minimum_runtime_scale;
            admit_preview_gpu_extent(config.gpu_extent_requirement, runtime_minimum_scale)?;
            let runtime_minimum_resolution =
                crate::app::preview_quality::preview_execution_resolution(
                    authored_resolution,
                    authored_resolution_scale,
                    runtime_minimum_scale,
                );
            let mut authored_output = PreviewMediaAuthoredOutputEvidence {
                mode: config.authored_output,
                resolution: authored_resolution,
                resolution_scale: authored_resolution_scale,
                full_extent: HeadlessViewerGpuExtent {
                    width: authored_full_resolution.width,
                    height: authored_full_resolution.height,
                },
                runtime_minimum_scale,
                runtime_minimum_extent: HeadlessViewerGpuExtent {
                    width: runtime_minimum_resolution.width,
                    height: runtime_minimum_resolution.height,
                },
                full_extent_executed: false,
            };
            install_perf_timeline_render_cache(
                realtime.preview()?,
                &root_dir.join("playback-timeline-render-cache"),
            )?;
            let decode_execution_journal = PreviewDecodeExecutionJournal::start_from_env(
                realtime.preview()?.decode_execution_watch(),
                config.scenario,
            )?;
            let mut readiness = PreviewReadinessCounts::default();
            let mut headless_gpu_preroll = HeadlessViewerGpuExecutionSummary::default();
            let mut headless_gpu = HeadlessViewerGpuExecutionSummary::default();
            let mut headless_gpu_adaptive_scale = HeadlessViewerGpuExecutionSummary::default();
            headless_gpu_preroll.adapter = Some(realtime.gpu()?.adapter_info().clone());
            headless_gpu.adapter = Some(realtime.gpu()?.adapter_info().clone());
            headless_gpu_adaptive_scale.adapter = Some(realtime.gpu()?.adapter_info().clone());
            let mut process_memory_evidence = PreviewProcessMemoryEvidenceCollector::default();
            let process_memory_probe = SystemPlatformService;
            let mut process_memory_sampler = None;

            state.seek(0)?;
            {
                let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                wait_for_headless_gpu_ready(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut headless_gpu_preroll,
                    config.ready_timeout,
                )?;
            }
            let observation_plan = continuous_playback_observation_plan(config.frame_count)?;
            let mut continuous_playback_window = None;
            let playback_case = run_case(
                "preview_media.continuous_playback_readiness",
                1,
                config.playback_threshold_ms,
                || {
                    state.play()?;
                    // Startup priming is a bounded hold, not a promise that frame zero
                    // remains current indefinitely. If cold decoder/GPU setup misses
                    // that hold, the authoritative Synthetic Clock must advance and
                    // the adapter establishes the first presentable *current* frame.
                    // Freezing the clock here leaves a terminal Late demand with no
                    // authority for replacement work.
                    let initial_ready_observation = {
                        let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                        wait_for_headless_gpu_ready_observation(
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut headless_gpu,
                            config.ready_timeout,
                        )?
                    };
                    anyhow::ensure!(
                        initial_ready_observation.current_gpu_ready,
                        "continuous playback failed to establish its exact starting presentation"
                    );
                    {
                        let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                        wait_for_headless_playback_preroll(
                            preview_service,
                            state,
                            gpu_adapter,
                            &mut headless_gpu,
                            config.ready_timeout,
                        )?;
                    }
                    // The declared continuous window begins only after cold-start
                    // priming has established a presentable current frame. Startup
                    // skips remain observable in Preview diagnostics but must not be
                    // charged to the later fixed-size clock-displacement ledger.
                    let prepared_memory = ProfessionalProcessMemorySampler::prepare()?;
                    state.begin_playback_evidence_run(
                        mondrian_playback::PlaybackEvidenceConfig::default(),
                    )?;
                    let playback_started = Instant::now();
                    process_memory_sampler = Some(prepared_memory.start(playback_started)?);
                    let start_frame = state.current_frame();
                    let mut opportunity_ledger = ContinuousPlaybackOpportunityLedger::new(
                        state.playback_epoch(),
                        start_frame,
                        config.frame_count,
                    )?;
                    let planned_terminal_frame = state
                        .last_content_frame()
                        .context("resolve continuous playback terminal frame")?;
                    realtime.begin_realtime(state, config.absolute_deadline)?;
                    for _ in 0..observation_plan.advancing_intervals {
                        if opportunity_ledger.classified_opportunities()
                            >= config
                                .frame_count
                                .saturating_sub(observation_plan.terminal_observations)
                        {
                            break;
                        }
                        let outcome = realtime.run_video_interval(
                            state,
                            &mut headless_gpu,
                            config.ready_timeout,
                        )?;
                        let HeadlessRealtimeIntervalOutcome::Advanced { epoch, frame, sample } =
                            outcome
                        else {
                            break;
                        };
                        opportunity_ledger.record(epoch, frame, sample, &mut readiness)?;
                    }
                    let _ = realtime.pump_preview_completion(state)?;
                    let terminal_epoch = state.playback_epoch();
                    let terminal_frame = state.current_frame();
                    if !opportunity_ledger.is_complete() {
                        let terminal_sample = realtime.complete_current_video_opportunity(
                            state,
                            &mut headless_gpu,
                            config.ready_timeout,
                        )?;
                        opportunity_ledger.record(
                            terminal_epoch,
                            terminal_frame,
                            terminal_sample,
                            &mut readiness,
                        )?;
                    }
                    let wall_duration_us =
                        playback_started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                    process_memory_evidence.observe_playback_duration(wall_duration_us);
                    let terminal = state.playback_engine.snapshot();
                    let window_playback = state.playback_evidence_report();
                    headless_gpu.seal_publication_window(
                        terminal_epoch,
                        start_frame,
                        config.frame_count,
                    );
                    continuous_playback_window = Some(ContinuousPlaybackWindowEvidence {
                        target_observations: config.frame_count,
                        observed_observations: opportunity_ledger.observed_opportunities(),
                        required_duration_us: minimum_continuous_window_duration_us(
                            observation_plan.advancing_intervals,
                            config.frame_interval_ns,
                        ),
                        start_frame,
                        terminal_frame: terminal.position.frame,
                        planned_terminal_frame,
                        reached_natural_end: terminal.state
                            == mondrian_playback::TransportState::Ended,
                        wall_duration_us,
                        playback: window_playback,
                    });
                    anyhow::ensure!(
                        opportunity_ledger.missed_opportunities() == readiness.missed_deadline,
                        "continuous playback opportunity ledger diverged from readiness evidence"
                    );
                    Ok(())
                },
            )?;
            let continuous_playback_window = continuous_playback_window
                .context("continuous playback case omitted its bounded window evidence")?;
            let process_memory_sampler = process_memory_sampler
                .take()
                .context("continuous playback omitted its process-memory sampler")?;
            for sample in process_memory_sampler.finish()? {
                process_memory_evidence.observe_playback(sample.observed_at_us, sample.sample);
            }
            let continuous_preview_diagnostics = realtime.realtime_preview_diagnostics()?;
            // Keep the measured coordinator stages separate from the adaptive
            // scale, seek and resize probes that reuse this session.
            let coordinator_timing = realtime
                .realtime_timing()
                .context("continuous playback omitted its coordinator timing")?;
            materialize_adaptive_scale_gpu_evidence(
                realtime,
                state,
                &mut headless_gpu_adaptive_scale,
                &headless_gpu.output_extents,
                &continuous_playback_window.playback,
                authored_output.full_extent,
                authored_output.runtime_minimum_scale,
                config.ready_timeout,
            )?;
            let _ = realtime.finish_realtime()?;
            {
                let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                drain_headless_gpu_submission(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut headless_gpu,
                    config.ready_timeout,
                )?;
            }
            let preview_decode_report =
                build_preview_decode_performance_report_with_required_access_modes(
                    continuous_preview_diagnostics
                        .decode_performance_summary(config.decode_slow_frame_budget_us),
                    config.scenario,
                    config.decode_slow_frame_budget_us,
                    &[PreviewDecodeAccessMode::PlaybackCursor],
                );
            let preview_render_report = continuous_preview_diagnostics
                .render_performance_summary(PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US)
                .map(|summary| {
                    build_preview_render_performance_report(
                        Some(summary),
                        config.scenario,
                        PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US,
                    )
                });
            let mut headless_gpu_post_window = HeadlessViewerGpuExecutionSummary {
                adapter: Some(realtime.gpu()?.adapter_info().clone()),
                ..HeadlessViewerGpuExecutionSummary::default()
            };
            let mut headless_gpu_resize = HeadlessViewerGpuExecutionSummary {
                adapter: Some(realtime.gpu()?.adapter_info().clone()),
                ..HeadlessViewerGpuExecutionSummary::default()
            };
            // The measured realtime window is complete. Move to the settled transport
            // family explicitly instead of relying on the cadence loop to land on the
            // Sequence's Ended boundary. The final candidate probe must establish a
            // durable output under that exact family before decoder residency is
            // released.
            state.pause()?;
            let seek_case = (config.seek_probe_count > 0)
                .then(|| {
                    run_case(
                        "preview_media.cross_region_seek_readiness",
                        1,
                        u128::from(config.seek_probe_count.saturating_add(1) as u64)
                            .saturating_mul(config.seek_threshold_per_settled_ms),
                        || {
                            let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                            run_headless_cross_region_seeks(
                                preview_service,
                                state,
                                gpu_adapter,
                                &mut headless_gpu_post_window,
                                config.sequence_frame_count,
                                config.seek_probe_count,
                                config.ready_timeout,
                            )
                        },
                    )
                })
                .transpose()?;

            let mut pause_seek_resume_probe = None;
            let pause_seek_resume_case = (config.resume_probe_frames > 0)
                .then(|| {
                    run_case(
                        "preview_media.pause_seek_resume_readiness",
                        1,
                        u128::from(config.resume_probe_frames as u64).saturating_mul(1_000),
                        || {
                            pause_seek_resume_probe = Some(run_headless_pause_seek_resume_probe(
                                realtime,
                                state,
                                &mut headless_gpu_post_window,
                                config.resume_probe_frames,
                                config.ready_timeout,
                            )?);
                            Ok(())
                        },
                    )
                })
                .transpose()?;

            let mut playback_resize_probe = None;
            let mut playback_resize_context = (config.resize_probe_frames > 0)
                .then(|| {
                    prepare_headless_playback_resize_probe(
                        realtime,
                        state,
                        &mut headless_gpu_resize,
                        config.ready_timeout,
                    )
                })
                .transpose()?;
            let playback_resize_case = (config.resize_probe_frames > 0)
                .then(|| {
                    run_case(
                        "preview_media.playback_viewer_resize_readiness",
                        1,
                        u128::from(config.resize_probe_frames as u64).saturating_mul(1_000),
                        || {
                            playback_resize_probe = Some(run_headless_playback_resize_probe(
                                realtime,
                                state,
                                &mut headless_gpu_resize,
                                playback_resize_context.as_mut().context(
                                    "playback-resize setup omitted its prepared context",
                                )?,
                                config.resize_probe_frames,
                                authored_resolution,
                                authored_resolution_scale,
                                authored_output.runtime_minimum_extent,
                                config.ready_timeout,
                            )?);
                            Ok(())
                        },
                    )
                })
                .transpose()?;

            let mut cancellation_recovery_probe = None;
            let cancellation_recovery_case = config
                .probe_cancellation_recovery
                .then(|| {
                    run_case(
                        "preview_media.cancellation_recovery",
                        1,
                        config.ready_timeout.as_millis().saturating_mul(2),
                        || {
                            let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                            cancellation_recovery_probe =
                                Some(run_headless_cancellation_recovery_probe(
                                    preview_service,
                                    state,
                                    gpu_adapter,
                                    &mut headless_gpu_post_window,
                                    config.sequence_frame_count,
                                    config.ready_timeout,
                                )?);
                            Ok(())
                        },
                    )
                })
                .transpose()?;

            let gpu_candidate_case = run_case(
                "preview_media.playback_gpu_candidate_ready",
                1,
                config.gpu_candidate_threshold_ms,
                || {
                    let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                    wait_for_headless_gpu_ready(
                        preview_service,
                        state,
                        gpu_adapter,
                        &mut headless_gpu_post_window,
                        config.ready_timeout,
                    )
                },
            )?;
            {
                let (preview_service, gpu_adapter) = realtime.bound_resources()?;
                settle_headless_preview_and_release_transport_media(
                    preview_service,
                    state,
                    gpu_adapter,
                    &mut headless_gpu_post_window,
                    config.ready_timeout,
                )?;
            }
            let gpu_timings = realtime
                .gpu_mut()?
                .finish_gpu_timings()
                .context("finish deferred headless Viewer GPU timestamp maps")?;
            distribute_gpu_timestamp_samples(
                &gpu_timings,
                &mut [
                    &mut headless_gpu_preroll,
                    &mut headless_gpu,
                    &mut headless_gpu_adaptive_scale,
                    &mut headless_gpu_post_window,
                    &mut headless_gpu_resize,
                ],
                1,
            );
            headless_gpu_post_window.discarded_gpu_timestamp_frames =
                realtime.gpu()?.discarded_gpu_timings();
            let native_video_gpu_timing = build_native_video_gpu_timing_report(
                realtime
                    .gpu_mut()?
                    .finish_native_import_gpu_timings()
                    .context("finish native-import Viewer GPU timing evidence")?,
                &[
                    &headless_gpu_preroll,
                    &headless_gpu,
                    &headless_gpu_adaptive_scale,
                    &headless_gpu_post_window,
                    &headless_gpu_resize,
                ],
            );
            process_memory_evidence
                .observe_post_stress(process_memory_probe.product_process_tree_memory());

            anyhow::ensure!(
                readiness.unavailable == 0,
                "continuous playback returned unavailable frames: {:?}; diagnostics: {:?}",
                readiness,
                realtime.preview()?.diagnostics()
            );
            anyhow::ensure!(
                headless_gpu.rendered_frames > 0,
                "continuous playback produced no real headless GPU executions"
            );
            anyhow::ensure!(
        headless_gpu_preroll.native_import_retained_sources_peak == 0
            && headless_gpu.native_import_retained_sources_peak == 0
            && headless_gpu_adaptive_scale.native_import_retained_sources_peak == 0
            && headless_gpu_post_window.native_import_retained_sources_peak == 0
            && headless_gpu_resize.native_import_retained_sources_peak == 0,
        "completed headless GPU outputs retained decoder sources after copy completion: preroll={}, playback={}, adaptive_scale={}, post_window={}, resize={}",
        headless_gpu_preroll.native_import_retained_sources_peak,
        headless_gpu.native_import_retained_sources_peak,
        headless_gpu_adaptive_scale.native_import_retained_sources_peak,
        headless_gpu_post_window.native_import_retained_sources_peak,
        headless_gpu_resize.native_import_retained_sources_peak
    );
            anyhow::ensure!(
                headless_gpu.stage_diagnostics.readback_stages == 0,
                "headless Viewer GPU execution introduced readback stages: {:?}",
                headless_gpu.stage_diagnostics
            );
            anyhow::ensure!(
                headless_gpu.stage_diagnostics.gpu_blockers == 0,
                "headless Viewer GPU execution reported blockers: {:?}",
                headless_gpu.stage_diagnostics
            );
            anyhow::ensure!(
                headless_gpu_adaptive_scale.stage_diagnostics.readback_stages == 0
                    && headless_gpu_adaptive_scale.stage_diagnostics.gpu_blockers == 0
                    && headless_gpu_adaptive_scale.fallback_count == 0,
                "adaptive-scale GPU qualification introduced fallback or blocked stages: {:?}",
                headless_gpu_adaptive_scale
            );
            if headless_gpu_adaptive_scale.rendered_frames > 0 {
                let expected_adaptive_layers =
                    u64::try_from(headless_gpu_adaptive_scale.rendered_frames)
                        .unwrap_or(u64::MAX)
                        .saturating_mul(u64::from(config.layers.count()));
                anyhow::ensure!(
                    headless_gpu_adaptive_scale
                        .compositing_diagnostics
                        .gpu_passthrough_frames
                        == 0
                        && headless_gpu_adaptive_scale
                            .compositing_diagnostics
                            .gpu_native_composites
                            >= headless_gpu_adaptive_scale.rendered_frames as u64
                        && u64::from(
                            headless_gpu_adaptive_scale
                                .rendered_decode_execution
                                .media_layers,
                        ) == expected_adaptive_layers,
                    "adaptive-scale GPU qualification did not execute the complete native multilayer path: {:?}",
                    headless_gpu_adaptive_scale
                );
            }

            let preview_diagnostics = realtime.preview()?.diagnostics();
            let media_color_issues = summarize_active_sequence_media_color_issues(state)?;
            let preview_color_report = build_preview_color_health_report(
                preview_diagnostics.color_health_summary(),
                config.scenario,
            );
            let decode_failure_codes = preview_playback_decode_failures(&preview_decode_report);
            let render_failure_codes = preview_render_report
                .as_ref()
                .map(preview_render_hard_failures)
                .unwrap_or_default();
            // Professional seek/cancellation qualification runs after the continuous
            // window. The collector report is cumulative, so its final snapshot keeps
            // the complete clock/delivery evidence and also includes those completed
            // warm, accurate, and superseded seek samples. The continuous-window
            // snapshot remains independently embedded in `continuous_playback_window`.
            let playback_evidence = state.playback_evidence_report();
            let multilayer_playback = (config.layers.count() > 1).then(|| {
                evaluate_multilayer_playback(
                    config.layers.count(),
                    headless_gpu.rendered_frames,
                    u64::from(headless_gpu.rendered_decode_execution.media_layers),
                    headless_gpu.compositing_diagnostics.gpu_passthrough_frames,
                    headless_gpu.compositing_diagnostics.gpu_native_composites,
                    &headless_gpu.output_extents,
                    &authored_output.full_extent,
                    &authored_output.runtime_minimum_extent,
                )
            });
            if let Some(multilayer) = multilayer_playback.as_ref() {
                anyhow::ensure!(
                    multilayer.passed,
                    "multilayer playback gate failed: {multilayer:?}"
                );
            }
            authored_output.full_extent_executed =
                headless_gpu.output_extents.contains(&authored_output.full_extent);
            let report = PreviewMediaPlaybackPerfReport {
                scenario: config.scenario,
                frames: config.frame_count,
                frame_interval_ns: config.frame_interval_ns,
                media_probe,
                authored_output,
                pause_seek_resume_probe,
                playback_resize_probe,
                multilayer_playback,
                readiness,
                headless_gpu_preroll,
                headless_gpu,
                headless_gpu_adaptive_scale,
                headless_gpu_post_window,
                headless_gpu_resize,
                cancellation_recovery_probe,
                real_media_gates: None,
                qualification_media_gates: None,
                professional_media_gates: None,
                media_color_issues,
                continuous_preview_diagnostics,
                preview_diagnostics,
                preview_color_report,
                decode_failure_codes,
                render_failure_codes,
                preview_decode_report,
                preview_render_report,
                continuous_playback_window,
                coordinator_timing,
                playback_evidence,
                process_memory_evidence: process_memory_evidence.report(),
                native_video_gpu_timing,
                owner_closure: None,
                cases: std::iter::once(playback_case)
                    .chain(seek_case)
                    .chain(pause_seek_resume_case)
                    .chain(playback_resize_case)
                    .chain(cancellation_recovery_case)
                    .chain(std::iter::once(gpu_candidate_case))
                    .collect(),
            };
            anyhow::ensure!(
                report
                    .headless_gpu
                    .output_extents
                    .contains(&report.authored_output.runtime_minimum_extent),
                "playback window never executed the production-selected GPU extent {:?} ({:?}): {:?}",
                report.authored_output.runtime_minimum_extent,
                report.authored_output.runtime_minimum_scale,
                report.headless_gpu.output_extents
            );
            validate_executed_adaptive_scaling(&report)?;
            if let Some(journal) = decode_execution_journal {
                journal.finish()?;
            }
            Ok(report)
        },
    )?;
    report.owner_closure = Some(owner_closure);
    Ok(report)
}

fn professional_min_frame_count(media: &PreviewPlaybackMediaProbeReport) -> anyhow::Result<usize> {
    professional_min_frame_count_for_interval(media.frame_interval_ns()?)
}

fn professional_min_frame_count_for_interval(interval_ns: u64) -> anyhow::Result<usize> {
    anyhow::ensure!(
        interval_ns > 0,
        "professional playback interval must be positive"
    );
    let required_ns = u128::from(PROFESSIONAL_MIN_OBSERVED_DURATION_US).saturating_mul(1_000);
    let frames = required_ns
        .saturating_add(u128::from(interval_ns).saturating_sub(1))
        .checked_div(u128::from(interval_ns))
        .unwrap_or(u128::MAX)
        // One interval closes the mathematical duration. A second, complete
        // source-frame interval is measurement guard so process-wall and
        // memory sampling cannot fail a 30-minute requirement by sub-frame
        // observation jitter.
        .saturating_add(2);
    usize::try_from(frames).context("professional playback frame count exceeds usize")
}

fn professional_cpal_observation_complete(
    required_frame_count: usize,
    observed_frame_count: usize,
    playback_duration_us: u64,
    callback_duration: Option<Duration>,
) -> bool {
    observed_frame_count >= required_frame_count
        && playback_duration_us >= PROFESSIONAL_MIN_OBSERVED_DURATION_US
        && callback_duration.is_some_and(|duration| {
            duration.as_micros() >= u128::from(PROFESSIONAL_MIN_OBSERVED_DURATION_US)
        })
}

fn source_backed_sequence_frame_count(
    proven_duration_us: u64,
    interval_ns: u64,
) -> anyhow::Result<usize> {
    anyhow::ensure!(
        interval_ns > 0,
        "source-backed frame interval must be positive"
    );
    let complete_frames = u128::from(proven_duration_us)
        .saturating_mul(1_000)
        .checked_div(u128::from(interval_ns))
        .unwrap_or(0);
    let safe_frames = complete_frames
        .checked_sub(1)
        .context("source duration does not cover two safe complete timeline frames")?;
    anyhow::ensure!(
        safe_frames >= 2,
        "source duration does not cover two safe complete timeline frames"
    );
    usize::try_from(safe_frames).context("source-backed frame count exceeds usize")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContinuousPlaybackObservationPlan {
    advancing_intervals: usize,
    terminal_observations: usize,
}

fn continuous_playback_observation_plan(
    total_observations: usize,
) -> anyhow::Result<ContinuousPlaybackObservationPlan> {
    let advancing_intervals = total_observations
        .checked_sub(1)
        .context("continuous playback requires one terminal observation")?;
    Ok(ContinuousPlaybackObservationPlan { advancing_intervals, terminal_observations: 1 })
}

/// Exact forward-playback opportunity accounting for the bounded performance
/// harness. Playback Engine demand identities remain the production authority;
/// this ledger only closes authored-frame gaps that elapsed before the harness
/// could sample them, so a clock skip cannot disappear from the readiness
/// denominator.
#[derive(Debug)]
struct ContinuousPlaybackOpportunityLedger {
    epoch: mondrian_playback::PlaybackEpoch,
    next_frame: i64,
    target_opportunities: usize,
    observed_opportunities: usize,
    missed_opportunities: usize,
}

impl ContinuousPlaybackOpportunityLedger {
    fn new(
        epoch: mondrian_playback::PlaybackEpoch,
        first_frame: i64,
        target_opportunities: usize,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            target_opportunities > 0,
            "continuous playback opportunity ledger requires a non-empty target"
        );
        Ok(Self {
            epoch,
            next_frame: first_frame,
            target_opportunities,
            observed_opportunities: 0,
            missed_opportunities: 0,
        })
    }

    fn record(
        &mut self,
        epoch: mondrian_playback::PlaybackEpoch,
        frame: i64,
        sample: HeadlessPreviewSample,
        readiness: &mut PreviewReadinessCounts,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            epoch == self.epoch,
            "continuous playback opportunity changed epoch: expected {:?}, observed {:?}",
            self.epoch,
            epoch
        );
        anyhow::ensure!(
            frame >= self.next_frame,
            "continuous playback opportunity was sampled twice or out of order: next={}, observed={frame}",
            self.next_frame
        );
        let missed = usize::try_from(frame.saturating_sub(self.next_frame))
            .context("continuous playback frame gap exceeds usize")?;
        let remaining = self.target_opportunities.saturating_sub(self.classified_opportunities());
        let missed_in_window = missed.min(remaining);
        self.missed_opportunities = self.missed_opportunities.saturating_add(missed_in_window);
        readiness.missed_deadline = readiness.missed_deadline.saturating_add(missed_in_window);
        if self.is_complete() {
            self.next_frame = frame.saturating_add(1);
            return Ok(());
        }
        self.observed_opportunities = self.observed_opportunities.saturating_add(1);
        self.next_frame = frame.saturating_add(1);
        record_headless_preview_readiness(readiness, sample);
        Ok(())
    }

    const fn observed_opportunities(&self) -> usize {
        self.observed_opportunities
    }

    const fn missed_opportunities(&self) -> usize {
        self.missed_opportunities
    }

    const fn classified_opportunities(&self) -> usize {
        self.observed_opportunities.saturating_add(self.missed_opportunities)
    }

    const fn is_complete(&self) -> bool {
        self.classified_opportunities() >= self.target_opportunities
    }
}

fn professional_native_video_gpu_timing_observation_capacity(
    frame_count: usize,
    seek_probe_count: usize,
) -> anyhow::Result<usize> {
    let candidate_budget = frame_count
        .checked_add(seek_probe_count)
        .and_then(|value| value.checked_add(PROFESSIONAL_NATIVE_VIDEO_GPU_CANDIDATE_OVERHEAD))
        .context("professional native-video GPU timing candidate budget overflowed")?;
    let observation_capacity = candidate_budget
        .checked_mul(PROFESSIONAL_NATIVE_VIDEO_GPU_IMPORTS_PER_CANDIDATE_BUDGET)
        .context("professional native-video GPU timing observation budget overflowed")?;
    anyhow::ensure!(
        observation_capacity <= PROFESSIONAL_NATIVE_VIDEO_GPU_OBSERVATION_CAPACITY_LIMIT,
        "professional native-video GPU timing observation capacity {observation_capacity} exceeds explicit hard limit {PROFESSIONAL_NATIVE_VIDEO_GPU_OBSERVATION_CAPACITY_LIMIT}"
    );
    Ok(observation_capacity)
}

fn professional_playback_case_budget_ms(frame_count: usize, interval_ns: u64) -> u128 {
    const PROFESSIONAL_CASE_OVERHEAD_MARGIN_MS: u128 = 5 * 60 * 1_000;
    (frame_count as u128)
        .saturating_mul(u128::from(interval_ns))
        .saturating_add(999_999)
        .saturating_div(1_000_000)
        .saturating_add(PROFESSIONAL_CASE_OVERHEAD_MARGIN_MS)
}

fn cross_region_seek_probe_source(index: usize, seek_count: usize) -> TimelineSeekSource {
    if index < seek_count / 2 {
        TimelineSeekSource::PointerDrag
    } else {
        TimelineSeekSource::Settled
    }
}

fn run_headless_cross_region_seeks(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    frame_count: usize,
    seek_count: usize,
    timeout_per_seek: Duration,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        frame_count > seek_count,
        "seek fixture has too few distinct regions"
    );
    let target_span = frame_count.saturating_sub(1);
    for index in 0..seek_count {
        let target = index
            .saturating_add(1)
            .saturating_mul(target_span)
            .checked_div(seek_count.saturating_add(1))
            .unwrap_or(0);
        // The fixed probe population is split evenly between interactive
        // PointerDrag latency and exact Settled latency. Each request must reach
        // a presentable result so both latency distributions are independently
        // auditable before the separate latest-wins supersession burst below.
        let source = cross_region_seek_probe_source(index, seek_count);
        state.seek_with_source(target as i64, source)?;
        if source == TimelineSeekSource::PointerDrag {
            wait_for_headless_scrub_then_settle(
                target as i64,
                preview_service,
                state,
                gpu_adapter,
                gpu_summary,
                timeout_per_seek,
            )?;
        } else {
            wait_for_headless_gpu_ready(
                preview_service,
                state,
                gpu_adapter,
                gpu_summary,
                timeout_per_seek,
            )?;
        }
    }

    // Scale the latest-wins gesture burst with the declared gate. A
    // professional gate already requests 100 settled regions and therefore
    // retains the 101-input stress burst. A short local gate must not silently
    // perform that professional workload while budgeting only its one
    // declared seek.
    let supersession_count = seek_count.saturating_add(1);
    anyhow::ensure!(
        frame_count > supersession_count,
        "seek fixture has too few latest-wins regions"
    );
    for index in 0..supersession_count {
        let target = supersession_count
            .saturating_sub(index)
            .saturating_mul(target_span)
            .checked_div(supersession_count.saturating_add(1))
            .unwrap_or(0);
        let source = if index.saturating_add(1) == supersession_count {
            TimelineSeekSource::Settled
        } else {
            TimelineSeekSource::PointerDrag
        };
        state.seek_with_source(target as i64, source)?;
        let _ = preview_service
            .gpu_preview_frame(state.preview_frame_execution_request(Instant::now()));
        thread::yield_now();
    }
    wait_for_headless_gpu_ready(
        preview_service,
        state,
        gpu_adapter,
        gpu_summary,
        timeout_per_seek,
    )?;
    wait_for_preview_work_quiescence(preview_service, state, timeout_per_seek)?;
    Ok(())
}

fn run_headless_pause_seek_resume_probe(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    observation_count: usize,
    timeout: Duration,
) -> anyhow::Result<PreviewPauseSeekResumeEvidence> {
    anyhow::ensure!(
        observation_count > 0,
        "pause-seek-resume probe requires at least one observation"
    );
    anyhow::ensure!(
        state.playback_engine.snapshot().state == mondrian_playback::TransportState::Paused,
        "pause-seek-resume probe must begin from Paused transport"
    );
    let preparation_deadline = Instant::now()
        .checked_add(timeout)
        .context("derive pause-seek-resume stopped-picture deadline")?;
    let preparation = realtime.prepare_stopped_picture(state, gpu_summary, preparation_deadline)?;
    anyhow::ensure!(
        preparation.exact_physical_picture_ready,
        "pause-seek-resume stopped preparation omitted its exact physical picture"
    );
    state.play()?;
    realtime.begin_realtime(state, None)?;
    let initial = realtime.complete_current_video_opportunity(state, gpu_summary, timeout)?;
    anyhow::ensure!(
        initial.current_gpu_ready,
        "resumed playback failed to establish an exact current presentation"
    );

    let start_frame = state.current_frame();
    let mut readiness = PreviewReadinessCounts::default();
    let mut observed_observations = 0usize;
    let mut first_epoch = None;
    let mut last_epoch = None;
    for _ in 0..observation_count {
        match realtime.run_video_interval(state, gpu_summary, timeout)? {
            HeadlessRealtimeIntervalOutcome::Advanced { epoch, sample, .. } => {
                let epoch = epoch.get();
                first_epoch.get_or_insert(epoch);
                last_epoch = Some(epoch);
                observed_observations = observed_observations.saturating_add(1);
                record_headless_preview_readiness(&mut readiness, sample);
            }
            HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } => {
                anyhow::bail!(
                    "resumed playback reached natural end before completing its observation window at frame {terminal_frame}"
                );
            }
        }
    }
    let _ = realtime.pump_preview_completion(state)?;
    let end_frame = state.current_frame();
    state.pause()?;
    let coordinator_timing = realtime.finish_realtime()?;
    let evidence = evaluate_pause_seek_resume(
        observation_count,
        observed_observations,
        start_frame,
        end_frame,
        first_epoch,
        last_epoch,
        coordinator_timing.maximum_frame_advance,
        coordinator_timing.max_consecutive_stale,
        readiness,
    );
    anyhow::ensure!(
        evidence.passed,
        "pause-seek-resume gate failed: {evidence:?}; last_preroll={:?}; realtime_timing={:?}; gpu_summary={:?}; preview_diagnostics={:?}",
        realtime.preview()?.last_video_preroll_observation_for_test(),
        coordinator_timing,
        gpu_summary,
        realtime.preview()?.diagnostics(),
    );
    Ok(evidence)
}

struct HeadlessPlaybackResizeProbeContext {
    root: AppUiAppRoot,
    start_frame: i64,
}

fn prepare_headless_playback_resize_probe(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<HeadlessPlaybackResizeProbeContext> {
    anyhow::ensure!(
        state.playback_engine.snapshot().state == mondrian_playback::TransportState::Paused,
        "playback-resize probe must begin from Paused transport"
    );

    state.seek(0)?;
    {
        let (preview_service, gpu_adapter) = realtime.bound_resources()?;
        wait_for_headless_gpu_ready(preview_service, state, gpu_adapter, gpu_summary, timeout)?;
    }
    let mut root = AppUiAppRoot::from_app_state(state);
    TreeWalker::layout(&mut root, Rect::new(0.0, 0.0, 1280.0, 720.0));
    state.play()?;
    let initial = {
        let (preview_service, gpu_adapter) = realtime.bound_resources()?;
        let initial = wait_for_headless_gpu_ready_observation(
            preview_service,
            state,
            gpu_adapter,
            gpu_summary,
            timeout,
        )?;
        wait_for_headless_playback_preroll(
            preview_service,
            state,
            gpu_adapter,
            gpu_summary,
            timeout,
        )?;
        initial
    };
    anyhow::ensure!(
        initial.current_gpu_ready,
        "resized playback failed to establish an exact current presentation"
    );

    // A user begins resizing an already-running Viewer, not an unobserved
    // transport whose first current-frame binding has never entered the
    // realtime coordinator. Warm that coordinator for one interval, then keep
    // the same driver/bindings for every measured resize interval.
    realtime.begin_realtime(state, None)?;
    match realtime.run_video_interval(state, gpu_summary, timeout)? {
        HeadlessRealtimeIntervalOutcome::Advanced { .. } => {}
        HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } => {
            anyhow::bail!(
                "resized playback reached natural end during coordinator warmup at frame {terminal_frame}"
            );
        }
    }

    Ok(HeadlessPlaybackResizeProbeContext { root, start_frame: state.current_frame() })
}

#[allow(clippy::too_many_arguments)]
fn run_headless_playback_resize_probe(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    context: &mut HeadlessPlaybackResizeProbeContext,
    observation_count: usize,
    authored_resolution: Resolution,
    authored_resolution_scale: f32,
    expected_runtime_extent: HeadlessViewerGpuExtent,
    timeout: Duration,
) -> anyhow::Result<PreviewPlaybackResizeEvidence> {
    anyhow::ensure!(
        observation_count > 0,
        "playback-resize probe requires at least one observation"
    );
    anyhow::ensure!(
        state.is_playing(),
        "prepared playback-resize probe lost Playing transport authority"
    );
    const WINDOW_BOUNDS: [(f32, f32); 4] = [
        (1280.0, 720.0),
        (1600.0, 900.0),
        (1024.0, 768.0),
        (1920.0, 1080.0),
    ];
    let mut window = PlaybackResizeWindow::new(observation_count, context.start_frame);
    for index in 0..observation_count {
        let (width, height) = WINDOW_BOUNDS[index % WINDOW_BOUNDS.len()];
        let bounds = Rect::new(0.0, 0.0, width, height);
        context.root.refresh_playback_frame_from_app_state(state, None);
        TreeWalker::layout(&mut context.root, bounds);
        let geometry = crate::app_ui::shell::viewer_presentation_geometry(&context.root, 1.0)
            .context("resized production UI root omitted Viewer presentation geometry")?;
        match realtime.run_video_interval(state, gpu_summary, timeout)? {
            HeadlessRealtimeIntervalOutcome::Advanced { epoch, sample, .. } => {
                window.observe(bounds, geometry, epoch.get(), sample);
            }
            HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } => {
                anyhow::bail!(
                    "resized playback reached natural end before completing its observation window at frame {terminal_frame}"
                );
            }
        }
    }
    let _ = realtime.pump_preview_completion(state)?;
    let end_frame = state.current_frame();
    state.pause()?;
    let coordinator_timing = realtime.finish_realtime()?;
    let authored_output_unchanged = state.active_sequence().is_some_and(|sequence| {
        sequence.settings.resolution == authored_resolution
            && sequence.settings.preview.resolution_scale == authored_resolution_scale
    });
    let authored_full_extent = HeadlessViewerGpuExtent {
        width: authored_resolution.width,
        height: authored_resolution.height,
    };
    let evidence = window.finish(
        end_frame,
        &coordinator_timing,
        authored_output_unchanged,
        &authored_full_extent,
        &expected_runtime_extent,
        &gpu_summary.output_extents,
    );
    anyhow::ensure!(
        evidence.passed,
        "playback-resize gate failed: {evidence:?}; authored_extent={authored_full_extent:?}; observed_gpu_extents={:?}; coordinator={:?}",
        gpu_summary.output_extents,
        coordinator_timing,
    );
    Ok(evidence)
}

fn run_headless_cancellation_recovery_probe(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    frame_count: usize,
    timeout: Duration,
) -> anyhow::Result<PreviewCancellationRecoveryEvidence> {
    anyhow::ensure!(
        frame_count >= 8,
        "cancellation-recovery probe requires at least eight Timeline frames"
    );
    // Start from the complete settled-output boundary. A queue-ordered Ready
    // output may still own its submitted native surface, and the prior
    // Interactive decoder session may retain its family residency after work
    // becomes quiescent. Without both retirements, the next decode can park in
    // OutputLeaseWait instead of entering the isolated Seek/PacketRead call
    // this probe declares.
    settle_headless_preview_and_release_transport_media(
        preview_service,
        state,
        gpu_adapter,
        gpu_summary,
        timeout,
    )?;
    let before = preview_service.diagnostics();
    let worker_before = interactive_decode_progress(before.decode_worker_execution)
        .context("cancellation-recovery probe has no Interactive Preview worker")?;
    let broker_cancellations_before = before.decode_cancellation.all.cancellations;
    let media_cancellation_checkpoints_before = before.decode_cancellation_checkpoints.total;
    let cancellation_terminations_before =
        isolated_demux_cancellation_terminations(before.decode_worker_execution);
    let isolated_checkpoints_before =
        before.decode_cancellation_checkpoints.isolated_demux_termination;
    let superseded_target_frame = frame_count.saturating_mul(3).saturating_div(4);
    let recovery_target_frame = frame_count.saturating_div(4);

    // Observe the short FFmpeg calls concurrently with candidate submission. On
    // Windows, sleeping even for a nominal 50 us can resume after an entire
    // local demux request has completed. The execution watch is explicitly
    // detached from Runtime ownership so qualification can sample it from a
    // separate thread without changing production scheduling.
    let execution_watch = preview_service.decode_execution_watch();
    let (stage_tx, stage_rx) = mpsc::sync_channel(1);
    let (observer_ready_tx, observer_ready_rx) = mpsc::sync_channel(0);
    let stage_observer = thread::spawn(move || {
        let deadline = Instant::now() + timeout;
        observer_ready_tx
            .send(())
            .map_err(|_| "cancellation probe stopped before observer startup".to_owned())?;
        let mut polls = 0_u32;
        loop {
            let snapshot = execution_watch.snapshot();
            let progress = interactive_decode_progress(snapshot).ok_or_else(|| {
                "Interactive Preview worker disappeared during cancellation probe".to_owned()
            })?;
            let active_demux_call = progress.request_sequence > worker_before.request_sequence
                && progress.isolated_demux.active_sessions > 0
                && matches!(
                    progress.stage,
                    PreviewDecodeExecutionStage::Seek | PreviewDecodeExecutionStage::PacketRead
                );
            if active_demux_call {
                return stage_tx
                    .send(Ok(progress.stage))
                    .map_err(|_| "cancellation probe stopped before stage publication".to_owned());
            }
            if Instant::now() >= deadline {
                let _ = stage_tx.send(Err(format!(
                    "timed out observing a real isolated-demux Seek/PacketRead before supersession; progress={progress:?}"
                )));
                return Ok(());
            }
            polls = polls.wrapping_add(1);
            if polls.is_multiple_of(1024) {
                thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
    });

    observer_ready_rx
        .recv_timeout(timeout)
        .context("isolated-demux stage observer did not start before its deadline")?;
    // Observe the same Interactive family that PointerDrag routes to.
    // Settled targets Still and cannot prove this worker was interrupted.
    state.seek_with_source(
        superseded_target_frame as i64,
        TimelineSeekSource::PointerDrag,
    )?;
    let _ =
        preview_service.gpu_preview_frame(state.preview_frame_execution_request(Instant::now()));
    let stage_before_supersession = stage_rx
        .recv_timeout(timeout)
        .context("isolated-demux stage observer did not publish before its deadline")?
        .map_err(anyhow::Error::msg)?;
    stage_observer
        .join()
        .map_err(|_| anyhow::anyhow!("isolated-demux stage observer panicked"))?
        .map_err(anyhow::Error::msg)?;

    state.seek_with_source(recovery_target_frame as i64, TimelineSeekSource::Settled)?;
    // Recovery must enter through the production Presentation Coordinator.
    // A raw Runtime request is used above only to place the deliberately
    // superseded decode inside isolated demux. Issuing one here could return
    // and immediately drop an already-prepared move-only GPU candidate before
    // its presentation ticket and execution lease reach the Headless Adapter.
    wait_for_headless_gpu_ready(preview_service, state, gpu_adapter, gpu_summary, timeout)?;
    wait_for_preview_work_quiescence(preview_service, state, timeout)?;
    anyhow::ensure!(
        state.current_frame() == recovery_target_frame as i64,
        "post-cancellation Viewer recovery presented the wrong Timeline frame: expected {recovery_target_frame}, observed {}",
        state.current_frame()
    );

    let after = preview_service.diagnostics();
    let broker_cancellation_delta = after
        .decode_cancellation
        .all
        .cancellations
        .saturating_sub(broker_cancellations_before);
    let media_cancellation_checkpoint_delta = after
        .decode_cancellation_checkpoints
        .total
        .saturating_sub(media_cancellation_checkpoints_before);
    let isolated_termination_delta =
        isolated_demux_cancellation_terminations(after.decode_worker_execution)
            .saturating_sub(cancellation_terminations_before);
    let isolated_checkpoint_delta = after
        .decode_cancellation_checkpoints
        .isolated_demux_termination
        .saturating_sub(isolated_checkpoints_before);
    anyhow::ensure!(
        broker_cancellation_delta > 0 && media_cancellation_checkpoint_delta > 0,
        "superseded real media execution did not produce matched Broker and media cancellation evidence: broker_delta={broker_cancellation_delta}, media_checkpoint_delta={media_cancellation_checkpoint_delta}, diagnostics={after:?}"
    );
    anyhow::ensure!(
        (isolated_termination_delta == 0) == (isolated_checkpoint_delta == 0),
        "isolated-demux termination and media checkpoint evidence disagree: termination_delta={isolated_termination_delta}, checkpoint_delta={isolated_checkpoint_delta}"
    );

    Ok(PreviewCancellationRecoveryEvidence {
        stage_before_supersession,
        superseded_target_frame,
        recovery_target_frame,
        broker_cancellation_delta,
        media_cancellation_checkpoint_delta,
        isolated_termination_delta,
        isolated_checkpoint_delta,
        recovery_presented: true,
    })
}

fn interactive_decode_progress(
    workers: crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics,
) -> Option<mondrian_media::PreviewDecodeExecutionProgress> {
    workers.non_playback.or(workers.any)
}

fn isolated_demux_cancellation_terminations(
    workers: crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics,
) -> u64 {
    [
        workers.any,
        workers.playback,
        workers.non_playback,
        workers.still,
    ]
    .into_iter()
    .flatten()
    .map(|progress| progress.isolated_demux.cancellation_terminations)
    .fold(0, u64::saturating_add)
}

fn wait_for_preview_work_quiescence(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    let work_watch = preview_service.work_watch();
    loop {
        let drain_target_revision = work_watch.revision();
        let pump_outcome = apply_headless_preview_outcome(preview_service, state);
        let diagnostics = preview_service.diagnostics();
        if diagnostics.scheduler.pending_requests == 0
            && diagnostics.worker_queue.queued_jobs == 0
            && diagnostics.worker_queue.in_flight_jobs == 0
        {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "preview work did not return to zero residency after latest-wins seek burst: {:?}",
            diagnostics
        );
        wait_for_headless_preview_revision(
            &work_watch,
            drain_target_revision,
            deadline,
            pump_outcome.needs_follow_up_poll,
        );
    }
}

fn wait_for_preview_idle_residency_release(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    timeout: Duration,
) -> anyhow::Result<()> {
    wait_for_preview_work_quiescence(preview_service, state, timeout)?;
    anyhow::ensure!(
        preview_service.try_release_settled_transport_all_media_residency(),
        "Preview output or work state was not settled while releasing decoder-backed media residency"
    );
    let deadline = Instant::now() + timeout;
    let work_watch = preview_service.work_watch();
    loop {
        let drain_target_revision = work_watch.revision();
        let diagnostics = preview_service.diagnostics();
        let work_remains = diagnostics.scheduler.pending_requests > 0
            || diagnostics.worker_queue.queued_jobs > 0
            || diagnostics.worker_queue.in_flight_jobs > 0;
        if !work_remains
            && diagnostics.decode_residency_required_acknowledgements
                == diagnostics.decode_residency_acknowledged_retirements
            && preview_decode_workers_idle_and_reaped(diagnostics.decode_worker_execution)
        {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "Preview workers did not retire decoder Sessions and reap demux helpers after idle residency release: {diagnostics:?}"
        );
        wait_for_headless_preview_revision(&work_watch, drain_target_revision, deadline, false);
    }
}

fn preview_decode_workers_idle_and_reaped(
    workers: crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics,
) -> bool {
    [
        workers.any,
        workers.playback,
        workers.non_playback,
        workers.still,
    ]
    .into_iter()
    .flatten()
    .all(|progress| {
        let demux = progress.isolated_demux;
        progress.stage == PreviewDecodeExecutionStage::Idle
            && demux.active_sessions == 0
            && demux.reaped_sessions() == demux.session_launches
    })
}

#[test]
fn preview_idle_release_requires_worker_idle_and_post_reap_accounting() {
    use mondrian_media::{PreviewDecodeExecutionProgress, PreviewIsolatedDemuxExecutionEvidence};

    let complete = PreviewDecodeExecutionProgress {
        isolated_demux: PreviewIsolatedDemuxExecutionEvidence {
            session_launches: 1,
            clean_closes: 1,
            ..PreviewIsolatedDemuxExecutionEvidence::default()
        },
        ..PreviewDecodeExecutionProgress::default()
    };
    let workers = crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics {
        playback: Some(complete),
        ..crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics::default()
    };
    assert!(preview_decode_workers_idle_and_reaped(workers));

    let mut still_retiring = complete;
    still_retiring.stage = PreviewDecodeExecutionStage::SessionRetire;
    assert!(!preview_decode_workers_idle_and_reaped(
        crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics {
            playback: Some(still_retiring),
            ..workers
        }
    ));

    let mut unreaped = complete;
    unreaped.isolated_demux.clean_closes = 0;
    unreaped.isolated_demux.active_sessions = 1;
    assert!(!preview_decode_workers_idle_and_reaped(
        crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics {
            playback: Some(unreaped),
            ..workers
        }
    ));

    assert!(!preview_decode_workers_idle_and_reaped(
        crate::app::preview_runtime::PreviewDecodeWorkerExecutionDiagnostics {
            playback: Some(complete),
            still: Some(unreaped),
            ..workers
        }
    ));
}

fn adaptive_scale_gpu_extents_satisfied(
    required: &[HeadlessViewerGpuExtent],
    continuous: &[HeadlessViewerGpuExtent],
    adaptive: &[HeadlessViewerGpuExtent],
) -> bool {
    required
        .iter()
        .all(|extent| continuous.contains(extent) || adaptive.contains(extent))
}

fn required_adaptive_scale_gpu_extents(
    playback: &PlaybackEvidenceReport,
    authored_full_extent: HeadlessViewerGpuExtent,
    runtime_minimum_scale: mondrian_playback::PreviewResolutionScale,
) -> anyhow::Result<Vec<HeadlessViewerGpuExtent>> {
    let extent_for_scale = |scale: mondrian_playback::PreviewResolutionScale| {
        let divisor = scale.dimension_divisor();
        HeadlessViewerGpuExtent {
            width: authored_full_extent.width.div_ceil(divisor),
            height: authored_full_extent.height.div_ceil(divisor),
        }
    };
    let coarser = |policy: mondrian_playback::PreviewResolutionScale| {
        if runtime_minimum_scale.dimension_divisor() > policy.dimension_divisor() {
            runtime_minimum_scale
        } else {
            policy
        }
    };
    let mut required = Vec::new();
    for (count, scale) in [
        (
            playback.preview_scale_reductions.to_half,
            mondrian_playback::PreviewResolutionScale::Half,
        ),
        (
            playback.preview_scale_reductions.to_quarter,
            mondrian_playback::PreviewResolutionScale::Quarter,
        ),
    ] {
        if count == 0 {
            continue;
        }
        let extent = extent_for_scale(coarser(scale));
        if !required.contains(&extent) {
            required.push(extent);
        }
    }
    Ok(required)
}

fn materialize_adaptive_scale_gpu_evidence(
    realtime: &mut HeadlessRealtimePlaybackSession,
    state: &mut AppState,
    adaptive_gpu: &mut HeadlessViewerGpuExecutionSummary,
    continuous_extents: &[HeadlessViewerGpuExtent],
    playback: &PlaybackEvidenceReport,
    authored_full_extent: HeadlessViewerGpuExtent,
    runtime_minimum_scale: mondrian_playback::PreviewResolutionScale,
    ready_timeout: Duration,
) -> anyhow::Result<()> {
    let required =
        required_adaptive_scale_gpu_extents(playback, authored_full_extent, runtime_minimum_scale)?;
    if adaptive_scale_gpu_extents_satisfied(
        &required,
        continuous_extents,
        &adaptive_gpu.output_extents,
    ) {
        return Ok(());
    }
    let policy = mondrian_playback::PlaybackPolicy::default();
    let interval_budget = policy
        .healthy_deliveries_to_recover
        .saturating_add(policy.pressure_window.saturating_mul(2))
        .saturating_add(4);
    for _ in 0..interval_budget {
        match realtime.run_video_interval(state, adaptive_gpu, ready_timeout)? {
            HeadlessRealtimeIntervalOutcome::Advanced { .. } => {}
            HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } => anyhow::bail!(
                "adaptive-scale GPU materialization reached authored end at frame {terminal_frame} before executing {required:?}"
            ),
        }
        if adaptive_scale_gpu_extents_satisfied(
            &required,
            continuous_extents,
            &adaptive_gpu.output_extents,
        ) {
            return Ok(());
        }
    }
    anyhow::bail!(
        "bounded adaptive-scale qualification did not execute required GPU extents {required:?}: continuous={continuous_extents:?}, adaptive={:?}",
        adaptive_gpu.output_extents
    )
}

fn validate_executed_adaptive_scaling(
    report: &PreviewMediaPlaybackPerfReport,
) -> anyhow::Result<()> {
    validate_executed_adaptive_scaling_for_window(
        &report.continuous_playback_window.playback,
        &report.headless_gpu.output_extents,
        &report.headless_gpu_adaptive_scale.output_extents,
        report.authored_output.full_extent,
        report.authored_output.runtime_minimum_scale,
    )
}

fn validate_executed_adaptive_scaling_for_window(
    playback: &PlaybackEvidenceReport,
    continuous_extents: &[HeadlessViewerGpuExtent],
    adaptive_extents: &[HeadlessViewerGpuExtent],
    authored_full_extent: HeadlessViewerGpuExtent,
    runtime_minimum_scale: mondrian_playback::PreviewResolutionScale,
) -> anyhow::Result<()> {
    let required =
        required_adaptive_scale_gpu_extents(playback, authored_full_extent, runtime_minimum_scale)?;
    anyhow::ensure!(
        adaptive_scale_gpu_extents_satisfied(
            &required,
            continuous_extents,
            adaptive_extents,
        ),
        "playback pressure did not execute its policy-selected GPU extents {:?}: continuous={:?}, adaptive={:?}",
        required,
        continuous_extents,
        adaptive_extents,
    );
    Ok(())
}

#[test]
fn cross_region_seek_probe_balances_completed_warm_and_accurate_samples() {
    let professional_sources = (0..100)
        .map(|index| cross_region_seek_probe_source(index, 100))
        .collect::<Vec<_>>();
    assert_eq!(
        professional_sources
            .iter()
            .filter(|source| **source == TimelineSeekSource::PointerDrag)
            .count(),
        50
    );
    assert_eq!(
        professional_sources
            .iter()
            .filter(|source| **source == TimelineSeekSource::Settled)
            .count(),
        50
    );
    assert_eq!(
        cross_region_seek_probe_source(0, 4),
        TimelineSeekSource::PointerDrag
    );
    assert_eq!(
        cross_region_seek_probe_source(1, 4),
        TimelineSeekSource::PointerDrag
    );
    assert_eq!(
        cross_region_seek_probe_source(2, 4),
        TimelineSeekSource::Settled
    );
    assert_eq!(
        cross_region_seek_probe_source(3, 4),
        TimelineSeekSource::Settled
    );
}

#[test]
fn adaptive_scaling_validation_uses_observed_scale_transitions_and_separate_gpu_evidence() {
    let full = HeadlessViewerGpuExtent { width: 3840, height: 2160 };
    let half = HeadlessViewerGpuExtent { width: 1920, height: 1080 };
    let quarter = HeadlessViewerGpuExtent { width: 960, height: 540 };
    let full_scale = mondrian_playback::PreviewResolutionScale::Full;
    let half_scale = mondrian_playback::PreviewResolutionScale::Half;

    let mut playback = mondrian_playback::PlaybackEvidenceCollector::default().report();
    playback.deliveries.degraded = 32;
    assert!(
        validate_executed_adaptive_scaling_for_window(
            &playback,
            &[full],
            &[],
            full,
            full_scale,
        )
        .is_ok(),
        "scattered degraded deliveries must not invent a scale transition the production policy never made"
    );

    playback.preview_scale_reductions.to_half = 1;
    assert!(validate_executed_adaptive_scaling_for_window(
        &playback,
        &[full],
        &[],
        full,
        full_scale,
    )
    .is_err());
    assert!(
        validate_executed_adaptive_scaling_for_window(
            &playback,
            &[full],
            &[half],
            full,
            full_scale,
        )
        .is_ok(),
        "the bounded extension may prove a policy-selected scale from the fixed window"
    );

    playback.preview_scale_reductions.to_quarter = 1;
    assert!(validate_executed_adaptive_scaling_for_window(
        &playback,
        &[full, half],
        &[],
        full,
        full_scale,
    )
    .is_err());
    assert!(validate_executed_adaptive_scaling_for_window(
        &playback,
        &[full, half],
        &[quarter],
        full,
        full_scale,
    )
    .is_ok());
    assert!(validate_executed_adaptive_scaling_for_window(
        &playback,
        &[half, quarter],
        &[],
        full,
        half_scale,
    )
    .is_ok());

    playback.evicted_event_count = 1;
    assert!(validate_executed_adaptive_scaling_for_window(
        &playback,
        &[full, half, quarter],
        &[],
        full,
        full_scale,
    )
    .is_ok());
}
#[test]
fn submitted_current_frame_can_fill_the_bounded_successor_slot() {
    assert!(headless_candidate_may_prepare_successor(
        HeadlessGpuCandidateStatus::Ready,
        || false,
    ));
    assert!(headless_candidate_may_prepare_successor(
        HeadlessGpuCandidateStatus::QueuedReady,
        || false,
    ));
    assert!(headless_candidate_may_prepare_successor(
        HeadlessGpuCandidateStatus::InFlight,
        || false,
    ));
    for status in [
        HeadlessGpuCandidateStatus::Loading,
        HeadlessGpuCandidateStatus::Backpressured,
        HeadlessGpuCandidateStatus::DroppedLate,
        HeadlessGpuCandidateStatus::Unavailable,
    ] {
        assert!(
            !headless_candidate_may_prepare_successor(status, || false),
            "{status:?} has no submitted current-frame owner for bounded successor work"
        );
    }
    assert!(headless_candidate_may_prepare_successor(
        HeadlessGpuCandidateStatus::DroppedLate,
        || true,
    ));
    assert!(!headless_candidate_may_prepare_successor(
        HeadlessGpuCandidateStatus::Unavailable,
        || true,
    ));
}

#[test]
fn headless_driver_always_runs_its_first_candidate_reconciliation() {
    let intent = headless_candidate_test_intent(7);

    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Loading,
        None,
        intent,
        PlaybackPreviewPumpOutcome::default(),
    ));
}

#[test]
fn completed_gpu_evidence_reopens_current_candidate_reconciliation() {
    let intent = headless_candidate_test_intent(7);
    let mut binding = None;
    apply_headless_candidate_binding(
        &mut binding,
        intent,
        HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
    );
    assert!(binding.is_some_and(|binding| binding.covers_current(intent)));

    apply_headless_candidate_binding(
        &mut binding,
        intent,
        HeadlessGpuCandidateBindingUpdate::RetryCurrentIntent,
    );

    assert!(binding.is_none());
    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Loading,
        binding,
        intent,
        PlaybackPreviewPumpOutcome::default(),
    ));
}

#[test]
fn consumed_demand_remains_satisfied_without_rebinding_to_no_demand() {
    let sampled = headless_candidate_test_intent(7);
    let after_completion = HeadlessGpuCandidateIntent {
        epoch: sampled.epoch,
        quality_revision: sampled.quality_revision,
        frame: sampled.frame,
        pending_demand: None,
    };
    let mut binding = None;

    apply_headless_candidate_binding(
        &mut binding,
        sampled,
        HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
    );
    apply_headless_candidate_binding(
        &mut binding,
        after_completion,
        HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
    );

    assert!(binding.is_some_and(|binding| binding.covers_current(after_completion)));
    assert_eq!(
        binding.map(|binding| binding.intent),
        Some(sampled),
        "callback reconciliation must preserve exact completed-demand authority"
    );
    assert!(!should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Ready,
        binding,
        after_completion,
        PlaybackPreviewPumpOutcome::default(),
    ));
    assert!(headless_candidate_is_ready_for_sample(
        HeadlessGpuCandidateStatus::Ready,
        binding,
        sampled,
        true,
    ));
    assert!(headless_candidate_is_ready_for_sample(
        HeadlessGpuCandidateStatus::Ready,
        binding,
        after_completion,
        true,
    ));
}

#[test]
fn consumed_demand_never_covers_a_new_quality_revision_at_the_same_frame() {
    let sampled = headless_candidate_test_intent(7);
    let revised = HeadlessGpuCandidateIntent {
        quality_revision: sampled.quality_revision.saturating_add(1),
        pending_demand: None,
        ..sampled
    };
    let binding = Some(satisfied_headless_candidate_binding(sampled));

    assert!(!binding.is_some_and(|binding| binding.covers_current(revised)));
    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Ready,
        binding,
        revised,
        PlaybackPreviewPumpOutcome::default(),
    ));
}

#[test]
fn non_gpu_candidate_replaces_prior_gpu_sample_binding_explicitly() {
    let mut output_binding = Some(HeadlessGpuCandidateOutputBinding::Gpu(
        crate::app::preview_execution::PreviewOutputKey::new(
            mondrian_core::types::SequenceId::new(),
            1,
            1,
            crate::app::preview_execution::PreviewSemanticIdentity::from_test_fingerprint([9; 32]),
        ),
    ));

    apply_headless_candidate_output_binding(
        &mut output_binding,
        HeadlessGpuCandidateOutputBindingUpdate::NonGpu,
    );

    assert_eq!(
        output_binding,
        Some(HeadlessGpuCandidateOutputBinding::NonGpu)
    );
}

#[test]
fn old_ready_binding_never_counts_for_one_or_many_advanced_frames() {
    let sampled = headless_candidate_test_intent(7);
    for current_frame in [8, 19] {
        let current = HeadlessGpuCandidateIntent {
            epoch: sampled.epoch,
            quality_revision: sampled.quality_revision,
            frame: current_frame,
            pending_demand: sampled.pending_demand,
        };
        assert!(!headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            Some(satisfied_headless_candidate_binding(sampled)),
            current,
            true,
        ));
    }
}

#[test]
fn gpu_capacity_retry_states_force_a_bounded_wait_even_with_preview_backlog() {
    let now = Instant::now();
    let deadline = now + Duration::from_secs(1);
    for status in [
        HeadlessGpuCandidateStatus::QueuedReady,
        HeadlessGpuCandidateStatus::InFlight,
        HeadlessGpuCandidateStatus::Backpressured,
        HeadlessGpuCandidateStatus::Unavailable,
    ] {
        // Model `needs_follow_up_poll = true`; capacity-bound states must
        // suppress that immediate retry.
        let immediate_follow_up = !status.requires_bounded_wait();
        assert_eq!(
            headless_preview_wait_budget(deadline, now, immediate_follow_up),
            Some(HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT),
        );
    }
}

#[test]
fn loading_candidate_does_not_retry_same_frame_and_demand_without_progress() {
    let intent = headless_candidate_test_intent(7);

    assert!(!should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Loading,
        Some(attempted_headless_candidate_binding(intent)),
        intent,
        PlaybackPreviewPumpOutcome::default(),
    ));
}

#[test]
fn loading_candidate_retries_same_intent_after_visible_progress() {
    let intent = headless_candidate_test_intent(7);

    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Loading,
        Some(attempted_headless_candidate_binding(intent)),
        intent,
        PlaybackPreviewPumpOutcome {
            visible_change: true,
            ..PlaybackPreviewPumpOutcome::default()
        },
    ));
}

#[test]
fn loading_candidate_consumes_candidate_only_retry_signal() {
    let intent = headless_candidate_test_intent(7);

    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Loading,
        Some(attempted_headless_candidate_binding(intent)),
        intent,
        PlaybackPreviewPumpOutcome {
            candidate_retry_required: true,
            ..PlaybackPreviewPumpOutcome::default()
        },
    ));
}

#[test]
fn loading_candidate_retries_same_frame_for_a_new_exact_demand() {
    let mut state = AppState::new();
    state.set_playback_frame_running(7);
    let first = HeadlessGpuCandidateIntent::from_state(&state);
    state.set_playback_frame_running(7);
    let second = HeadlessGpuCandidateIntent::from_state(&state);
    assert_ne!(first.pending_demand, second.pending_demand);

    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Ready,
        Some(satisfied_headless_candidate_binding(first)),
        second,
        PlaybackPreviewPumpOutcome::default(),
    ));
}

#[test]
fn loading_candidate_retries_when_the_timeline_frame_changes() {
    let intent = headless_candidate_test_intent(7);
    let next_frame = HeadlessGpuCandidateIntent { frame: 8, ..intent };

    assert!(should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Loading,
        Some(attempted_headless_candidate_binding(intent)),
        next_frame,
        PlaybackPreviewPumpOutcome::default(),
    ));
}

#[test]
fn ready_candidate_is_stable_for_the_same_exact_intent() {
    let intent = headless_candidate_test_intent(7);

    assert!(!should_attempt_headless_gpu_candidate(
        HeadlessGpuCandidateStatus::Ready,
        Some(satisfied_headless_candidate_binding(intent)),
        intent,
        PlaybackPreviewPumpOutcome {
            visible_change: true,
            ..PlaybackPreviewPumpOutcome::default()
        },
    ));
}

fn headless_candidate_test_intent(frame: i64) -> HeadlessGpuCandidateIntent {
    let mut state = AppState::new();
    state.set_playback_frame_running(frame);
    HeadlessGpuCandidateIntent::from_state(&state)
}

fn attempted_headless_candidate_binding(
    intent: HeadlessGpuCandidateIntent,
) -> HeadlessGpuCandidateBinding {
    HeadlessGpuCandidateBinding {
        intent,
        state: HeadlessGpuCandidateBindingState::Attempted,
    }
}

fn satisfied_headless_candidate_binding(
    intent: HeadlessGpuCandidateIntent,
) -> HeadlessGpuCandidateBinding {
    HeadlessGpuCandidateBinding {
        intent,
        state: HeadlessGpuCandidateBindingState::Satisfied,
    }
}

fn drain_headless_gpu_submission(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("derive bounded Headless GPU drain deadline")?;
    let work_watch = preview_service.work_watch();
    while gpu_adapter.has_submission_in_flight() {
        let drain_target_revision = work_watch.revision();
        let pump_outcome = apply_headless_preview_outcome(preview_service, state);
        let attempt = execute_headless_gpu_candidate(
            preview_service,
            state,
            gpu_adapter,
            gpu_summary,
            HeadlessGpuCompletionDeadline::at(deadline),
        )?;
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out draining exact Headless Viewer GPU submission; next_wake={:?}, diagnostics={:?}",
            gpu_adapter.next_submission_wake(),
            preview_service.diagnostics()
        );
        if gpu_adapter.has_submission_in_flight() {
            wait_for_headless_preview_revision(
                &work_watch,
                drain_target_revision,
                gpu_adapter.next_submission_wake().unwrap_or(deadline).min(deadline),
                pump_outcome.needs_follow_up_poll && !attempt.status.requires_bounded_wait(),
            );
        }
    }
    Ok(())
}

fn settle_headless_preview_and_release_transport_media(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<()> {
    wait_for_headless_gpu_ready(preview_service, state, gpu_adapter, gpu_summary, timeout)?;
    drain_headless_gpu_submission(preview_service, state, gpu_adapter, gpu_summary, timeout)?;
    // The Adapter's bounded successor staging owns complete PreviewGpuFrames,
    // including native decoder outputs. An explicit all-media release must
    // consume these speculative owners before asking worker-local Sessions to
    // prove that their output leases reached zero. The current physical output
    // remains intact and continues to justify the stopped transport boundary.
    gpu_adapter
        .retain_staged_successor_intents(&[])
        .context("retire staged physical upload horizon")?;
    wait_for_preview_idle_residency_release(preview_service, state, timeout)
}

// Pointer motion may publish a near-keyframe Degraded ticket. Complete the
// actual drag/release lifecycle, then require the exact frame within the same
// original per-sample budget; Degraded never becomes a Ready observation.
fn wait_for_headless_scrub_then_settle(
    frame: i64,
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    wait_for_headless_gpu_ready_observation_impl(
        preview_service,
        state,
        gpu_adapter,
        gpu_summary,
        timeout,
        true,
    )
    .context("observe the bound drag presentation before release")?;
    state.seek(frame)?;
    wait_for_headless_gpu_ready(
        preview_service,
        state,
        gpu_adapter,
        gpu_summary,
        deadline.saturating_duration_since(Instant::now()),
    )
    .context("require an exact Ready picture after the settled release")
}

fn headless_scrub_presentation_matches_sample(
    status: HeadlessGpuCandidateStatus,
    binding: Option<HeadlessGpuCandidateBinding>,
    intent: HeadlessGpuCandidateIntent,
    output_binding_matches: bool,
) -> bool {
    status == HeadlessGpuCandidateStatus::PresentedDegraded
        && output_binding_matches
        && binding.is_some_and(|binding| {
            binding.state == HeadlessGpuCandidateBindingState::Satisfied
                && binding.covers_current(intent)
        })
}

#[test]
fn degraded_scrub_observation_requires_its_exact_delivered_gpu_binding() {
    let intent = headless_candidate_test_intent(7);
    let binding = HeadlessGpuCandidateBinding {
        intent,
        state: HeadlessGpuCandidateBindingState::Satisfied,
    };
    let status = HeadlessGpuCandidateStatus::PresentedDegraded;
    assert!(headless_scrub_presentation_matches_sample(
        status,
        Some(binding),
        intent,
        true
    ));
    assert!(!headless_candidate_is_ready_for_sample(
        status,
        Some(binding),
        intent,
        true
    ));
    assert!(!headless_scrub_presentation_matches_sample(
        status, None, intent, true
    ));
    assert!(!headless_scrub_presentation_matches_sample(
        status,
        Some(binding),
        intent,
        false
    ));
    assert!(!headless_scrub_presentation_matches_sample(
        status,
        Some(HeadlessGpuCandidateBinding {
            state: HeadlessGpuCandidateBindingState::Attempted,
            ..binding
        }),
        intent,
        true,
    ));
    assert!(!headless_scrub_presentation_matches_sample(
        status,
        Some(binding),
        HeadlessGpuCandidateIntent { frame: 8, ..intent },
        true,
    ));
    assert!(!headless_scrub_presentation_matches_sample(
        HeadlessGpuCandidateStatus::Unavailable,
        Some(binding),
        intent,
        true,
    ));
}

fn wait_for_headless_gpu_ready(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<()> {
    wait_for_headless_gpu_ready_observation(
        preview_service,
        state,
        gpu_adapter,
        gpu_summary,
        timeout,
    )
    .map(|_| ())
}

fn wait_for_headless_gpu_ready_observation(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<HeadlessPreviewSample> {
    wait_for_headless_gpu_ready_observation_impl(
        preview_service,
        state,
        gpu_adapter,
        gpu_summary,
        timeout,
        false,
    )
}

fn wait_for_headless_gpu_ready_observation_impl(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
    allow_scrub_presentation: bool,
) -> anyhow::Result<HeadlessPreviewSample> {
    let deadline = Instant::now() + timeout;
    let work_watch = preview_service.work_watch();
    let mut candidate_binding = None;
    let mut candidate_output_binding = None;
    let mut candidate_status = HeadlessGpuCandidateStatus::Loading;
    loop {
        let drain_target_revision = work_watch.revision();
        let now = Instant::now();
        if state.is_playing() {
            state.advance_playback_clock_at(now);
        }
        let pump_outcome = apply_headless_preview_outcome(preview_service, state);
        let current_intent = HeadlessGpuCandidateIntent::from_state(state);
        let attempt_gate = should_attempt_headless_gpu_candidate(
            candidate_status,
            candidate_binding,
            current_intent,
            pump_outcome,
        );
        if attempt_gate {
            let attempt = execute_headless_gpu_candidate(
                preview_service,
                state,
                gpu_adapter,
                gpu_summary,
                HeadlessGpuCompletionDeadline::at(deadline),
            )?;
            candidate_status = attempt.status;
            apply_headless_candidate_binding(
                &mut candidate_binding,
                current_intent,
                attempt.binding,
            );
            apply_headless_candidate_output_binding(
                &mut candidate_output_binding,
                attempt.output_binding,
            );
        }
        let sampled_intent = HeadlessGpuCandidateIntent::from_state(state);
        let output_binding_matches = headless_candidate_output_binding_matches(
            candidate_output_binding.as_ref(),
            preview_service,
        );
        let current_gpu_ready = headless_candidate_is_ready_for_sample(
            candidate_status,
            candidate_binding,
            sampled_intent,
            output_binding_matches,
        );
        let scrub_presented = allow_scrub_presentation
            && state.last_timeline_seek_source == TimelineSeekSource::PointerDrag
            && headless_scrub_presentation_matches_sample(
                candidate_status,
                candidate_binding,
                sampled_intent,
                output_binding_matches,
            );
        if current_gpu_ready || scrub_presented {
            return Ok(HeadlessPreviewSample {
                current_gpu_ready,
                stale_output_available: preview_service.has_retained_gpu_output(),
                unavailable: false,
            });
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for a real headless Viewer GPU output; current_intent={sampled_intent:?}, candidate_status={candidate_status:?}, candidate_binding={candidate_binding:?}, candidate_output_binding={candidate_output_binding:?}, output_binding_matches={output_binding_matches}, pending_demand={:?}, transport={:?}, unavailability={:?}, diagnostics={:?}",
            state.pending_playback_frame_demand_identity(),
            state.playback_engine.snapshot(),
            preview_service.last_unavailability(),
            preview_service.diagnostics()
        );
        wait_for_headless_preview_revision(
            &work_watch,
            drain_target_revision,
            deadline,
            pump_outcome.needs_follow_up_poll && !candidate_status.requires_bounded_wait(),
        );
    }
}

#[test]
fn terminal_headless_observation_closes_a_consumed_exact_demand_without_ready() {
    let target = headless_candidate_test_intent(7);
    let target_demand = target.pending_demand.expect("running intent demand");
    let resolved = HeadlessGpuCandidateIntent { pending_demand: None, ..target };

    assert!(!headless_demand_resolved_without_ready(target, target,));
    assert!(headless_demand_resolved_without_ready(target, resolved,));
    assert_ne!(resolved.pending_demand, Some(target_demand));
}

#[test]
fn terminal_headless_observation_retargets_only_a_newer_exact_quality_demand() {
    let target = headless_candidate_test_intent(7);
    let target_demand = target.pending_demand.expect("running intent demand");
    let revised_quality = target.quality_revision.saturating_add(1);
    let revised_demand = mondrian_playback::FrameDemandIdentity {
        quality_revision: revised_quality,
        ..target_demand
    };
    let revised = HeadlessGpuCandidateIntent {
        quality_revision: revised_quality,
        pending_demand: Some(revised_demand),
        ..target
    };

    assert!(headless_terminal_observation_may_retarget_quality(
        target, revised
    ));
    assert!(!headless_terminal_observation_may_retarget_quality(
        target,
        HeadlessGpuCandidateIntent { frame: 8, ..revised }
    ));
    assert!(!headless_terminal_observation_may_retarget_quality(
        target,
        HeadlessGpuCandidateIntent { pending_demand: None, ..revised }
    ));
}

fn wait_for_headless_playback_preroll(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    gpu_summary: &mut HeadlessViewerGpuExecutionSummary,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("derive bounded Headless playback-preroll deadline")?;
    let work_watch = preview_service.work_watch();
    while state.is_playback_priming() {
        let drain_target_revision = work_watch.revision();
        let pump_outcome = apply_headless_preview_outcome(preview_service, state);
        let now = Instant::now();
        state.advance_playback_clock_at(now);
        let attempt = execute_headless_gpu_candidate(
            preview_service,
            state,
            gpu_adapter,
            gpu_summary,
            HeadlessGpuCompletionDeadline::at(deadline),
        )?;
        if state.is_playback_priming()
            && matches!(
                attempt.status,
                HeadlessGpuCandidateStatus::Ready | HeadlessGpuCandidateStatus::QueuedReady
            )
        {
            let _ = prepare_headless_preview_successor(
                preview_service,
                state,
                gpu_adapter,
                HeadlessGpuCompletionDeadline::at(deadline),
                true,
            )?;
            let _ = stage_headless_preview_lookahead(preview_service, state, gpu_adapter)?;
        }
        anyhow::ensure!(
            now < deadline,
            "timed out waiting for bounded playback video preroll; diagnostics: {:?}",
            preview_service.diagnostics()
        );
        wait_for_headless_preview_revision(
            &work_watch,
            drain_target_revision,
            deadline,
            pump_outcome.needs_follow_up_poll && !attempt.status.requires_bounded_wait(),
        );
    }
    Ok(())
}

fn record_headless_preview_readiness(
    counts: &mut PreviewReadinessCounts,
    sample: HeadlessPreviewSample,
) {
    if sample.current_gpu_ready {
        counts.ready = counts.ready.saturating_add(1);
    } else if sample.stale_output_available {
        counts.stale = counts.stale.saturating_add(1);
    } else if sample.unavailable {
        counts.unavailable = counts.unavailable.saturating_add(1);
    } else {
        counts.loading = counts.loading.saturating_add(1);
    }
}
fn apply_headless_preview_outcome(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
) -> super::playback_preview::PlaybackPreviewPumpOutcome {
    pump_playback_preview(state, preview_service)
}

fn build_app_ui_perf_state(
    root_dir: &Path,
    asset_count: usize,
    clip_count: usize,
    effect_count: usize,
) -> anyhow::Result<AppState> {
    let library = AssetLibrary::open(root_dir.join("library"))?;
    let mut asset_ids = Vec::with_capacity(asset_count);
    for index in 0..asset_count {
        let id = if index % 5 == 0 {
            library.create_adjustment_layer_asset(Some(&format!("Adjustment {index:04}")))?
        } else {
            library.create_solid_color_asset(Some(&format!("Solid {index:04}")))?
        };
        asset_ids.push(id);
    }

    let mut sequence = Sequence::new("App UI perf");
    sequence.video_tracks.clear();
    sequence.audio_tracks.clear();

    let video_track_count = 8usize;
    let audio_track_count = 6usize;
    for index in 0..video_track_count {
        sequence.video_tracks.push(Track::new_video(format!("V{}", index + 1)));
    }
    for index in 0..audio_track_count {
        sequence.audio_tracks.push(Track::new_audio(format!("A{}", index + 1)));
    }
    sequence.audio_program = mondrian_timeline::AudioProgram::for_tracks(
        sequence.audio_tracks.iter().map(|track| track.id),
    );

    let tb = sequence.time_base();
    let effect_types = [
        EffectType::GaussianBlur,
        EffectType::Sharpen,
        EffectType::BasicCorrection,
        EffectType::Vignette,
        EffectType::ChromaticAberration,
        EffectType::Grain,
    ];
    let mut remaining_effects = effect_count;
    let mut first_clip = None;
    let mut first_effect = None;

    for index in 0..clip_count {
        let track_index = index % video_track_count;
        let lane_index = index / video_track_count;
        let position = tt((lane_index as i64) * 96, tb);
        let duration = tt(72 + (index % 5) as i64 * 6, tb);
        let asset_id = asset_ids[index % asset_ids.len()];
        let mut clip = if index % 5 == 0 {
            Clip::new_adjustment_layer(asset_id, position, duration).expect("valid clip")
        } else {
            let color = Color::from_hex(0x244C7A + ((index as u32 * 997) & 0x003F3F));
            Clip::new_solid_color(asset_id, color, position, duration).expect("valid clip")
        };
        clip.label = Some(format!("Clip {index:04}"));

        let local_effects = remaining_effects.min(if index % 3 == 0 { 3 } else { 1 });
        for effect_offset in 0..local_effects {
            let effect_type = effect_types[(index + effect_offset) % effect_types.len()].clone();
            let effect_id = clip.add_effect_node(EffectNode::with_defaults(effect_type));
            first_effect.get_or_insert(effect_id);
            remaining_effects -= 1;
        }

        first_clip.get_or_insert((sequence.video_tracks[track_index].id, clip.id));
        sequence.video_tracks[track_index].add_clip(clip)?;
    }

    sequence.playhead = tt(0, tb);
    sequence.mark_out(sequence.total_duration().expect("valid duration"));
    let sequence_id = sequence.id;

    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    state.test_set_active_sequence(sequence_id);
    state.test_set_default_sequence(sequence_id);
    state.test_set_sequences(vec![sequence.clone()]);
    state.test_set_sequence(Some(sequence));

    if let Some((track_id, clip_id)) = first_clip {
        state.replace_clip_selection(vec![SelectedClipRef {
            track_id,
            is_video_track: true,
            clip_id,
        }]);
        if let Some(effect_id) = first_effect {
            let _ = state.select_effect_by_id(clip_id, effect_id);
        }
    }

    Ok(state)
}

fn generate_preview_media_fixture(path: &Path) -> anyhow::Result<bool> {
    generate_preview_media_fixture_with_size(path, 320, 180, 2)
}

fn generate_preview_media_fixture_with_size(
    path: &Path,
    width: u32,
    height: u32,
    duration_secs: u32,
) -> anyhow::Result<bool> {
    let mut availability = mondrian_media::ffmpeg_command()?;
    let development_search_path = availability.get_program() == std::ffi::OsStr::new("ffmpeg");
    match availability.arg("-version").output() {
        Err(error) if development_search_path && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(false)
        }
        Err(error) => return Err(error.into()),
        Ok(output) => anyhow::ensure!(
            output.status.success(),
            "FFmpeg fixture version probe failed: {output:?}"
        ),
    }

    let status = mondrian_media::ffmpeg_command()?
        .arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-f")
        .arg("lavfi")
        .arg("-i")
        .arg(format!(
            "testsrc2=size={width}x{height}:rate=30:duration={duration_secs}"
        ))
        .arg("-an")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("ultrafast")
        .arg("-crf")
        .arg("18")
        .arg("-pix_fmt")
        .arg("yuv420p")
        .arg("-color_range")
        .arg("tv")
        .arg("-colorspace")
        .arg("bt709")
        .arg("-color_primaries")
        .arg("bt709")
        .arg("-color_trc")
        .arg("bt709")
        .arg(path)
        .status()?;

    Ok(status.success() && path.exists())
}

fn build_preview_media_perf_state(
    root_dir: &Path,
    video_path: &Path,
    frame_count: usize,
) -> anyhow::Result<AppState> {
    build_preview_media_perf_state_with_media_info(root_dir, video_path, None, frame_count)
}

fn build_preview_media_perf_state_with_media_info(
    root_dir: &Path,
    video_path: &Path,
    media_info: Option<MediaInfo>,
    frame_count: usize,
) -> anyhow::Result<AppState> {
    let media_info = match media_info {
        Some(media_info) => media_info,
        None => probe_media_info(video_path)
            .with_context(|| format!("probe playback media {}", video_path.display()))?,
    };
    let probed_frame_rate = media_info
        .primary_video()
        .filter(|video| {
            video.frame_rate_proven && video.frame_rate.num > 0 && video.frame_rate.den > 0
        })
        .map(|video| canonical_preview_probe_sequence_frame_rate(video.frame_rate))
        .transpose()?;
    build_preview_media_state_on_grid(
        root_dir,
        video_path,
        media_info,
        frame_count,
        probed_frame_rate.unwrap_or(Rational::FPS_30),
        PreviewMediaAuthoredOutput::SequenceDefault,
    )
}

// Source average cadence is diagnostic metadata. An explicitly authored
// Sequence grid never reinterprets source timestamps, duration or playback rate.
fn build_preview_media_state_on_grid(
    root_dir: &Path,
    video_path: &Path,
    media_info: MediaInfo,
    frame_count: usize,
    sequence_frame_rate: Rational,
    authored_output: PreviewMediaAuthoredOutput,
) -> anyhow::Result<AppState> {
    anyhow::ensure!(
        Rational::SEQUENCE_FRAME_RATES.contains(&sequence_frame_rate),
        "unsupported authored Sequence grid: {sequence_frame_rate}"
    );
    let library = AssetLibrary::open(root_dir.join("library"))?;
    let resolution = media_info
        .primary_video()
        .map(|video| Resolution { width: video.width, height: video.height })
        .context("Preview source has no picture stream")?;
    let asset_id = commit_perf_media_probe(&library, video_path, media_info)?;

    let mut sequence = Sequence::new("Preview media perf");
    let mut settings = sequence.settings.clone();
    settings.frame_rate = sequence_frame_rate;
    sequence.apply_settings(settings)?;
    configure_preview_media_authored_output(&mut sequence, authored_output, resolution)?;
    let tb = sequence.time_base();
    let duration = tt(frame_count as i64, tb);
    sequence.video_tracks[0]
        .add_clip(Clip::new(asset_id, tt(0, tb), duration).expect("valid clip"))?;
    sequence.playhead = tt(0, tb);
    sequence.mark_out(duration);
    let sequence_id = sequence.id;

    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    state.test_set_active_sequence(sequence_id);
    state.test_set_default_sequence(sequence_id);
    state.test_set_sequences(vec![sequence.clone()]);
    state.test_set_sequence(Some(sequence));
    Ok(state)
}

fn configure_preview_media_authored_output(
    sequence: &mut Sequence,
    mode: PreviewMediaAuthoredOutput,
    source_resolution: Resolution,
) -> mondrian_core::Result<()> {
    if mode == PreviewMediaAuthoredOutput::SequenceDefault {
        return Ok(());
    }
    let mut settings = sequence.settings.clone();
    settings.resolution = source_resolution;
    settings.preview.resolution_scale = 1.0;
    sequence.apply_settings(settings)
}

fn configure_playback_probe_effects(
    state: &mut AppState,
    sequence_id: mondrian_core::SequenceId,
) -> anyhow::Result<()> {
    use mondrian_core::{
        automation::{PropertyHost, PropertyMutation},
        effect_data::EffectType,
        PropertyValue,
    };
    use mondrian_effects::instantiate_effect_node;

    // Both media layers cross a spatial boundary between two point operations.
    // Opposite offsets keep the two programs and their sampled inputs distinct.
    for (index, sign) in [(0, 1.0), (1, -1.0)] {
        let mut grade = instantiate_effect_node(EffectType::BrightnessContrast)?;
        grade.set_static_value_by_parameter(
            &EffectType::BrightnessContrast.parameter_id("brightness")?,
            PropertyValue::Float(10.0 * sign),
        )?;
        let mut correction = instantiate_effect_node(EffectType::ChromaticAberrationRemoval)?;
        correction.set_static_value_by_parameter(
            &EffectType::ChromaticAberrationRemoval.parameter_id("lateral")?,
            PropertyValue::Float(0.75 * sign),
        )?;
        let invert = instantiate_effect_node(EffectType::Invert)?;
        state.commit_sequence_edit(sequence_id, "配置双轨效果播放探针", |sequence| {
            let clip = sequence
                .video_tracks
                .iter_mut()
                .filter_map(|track| track.clips.first_mut())
                .nth(index)
                .ok_or_else(|| mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "configure_playback_probe_effects".to_owned(),
                    reason: format!("missing video clip on layer {index}"),
                })?;
            if index == 1 {
                // Native surfaces prove opacity. Without a mix the upper clip
                // can legitimately eliminate the complete lower chain.
                clip.apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.to_owned(),
                    value: PropertyValue::Float(0.5),
                })?;
            }
            for effect in [grade, correction, invert] {
                clip.add_effect_node(effect);
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn configure_preview_media_dual_video_layers(sequence: &mut Sequence) -> mondrian_core::Result<()> {
    let first_clip = sequence
        .video_tracks
        .first()
        .and_then(|track| track.clips.first())
        .ok_or_else(|| mondrian_core::MondrianError::WorkflowStepFailed {
            step_id: "configure_preview_media_dual_video_layers".to_owned(),
            reason: "primary video Track has no media Clip".to_owned(),
        })?;
    let asset_id = first_clip.media_asset_id().ok_or_else(|| {
        mondrian_core::MondrianError::WorkflowStepFailed {
            step_id: "configure_preview_media_dual_video_layers".to_owned(),
            reason: "primary video Clip is not file-backed media".to_owned(),
        }
    })?;
    let position = first_clip.position;
    let duration = first_clip.duration;
    let mut second_clip = Clip::new(asset_id, position, duration)?;
    second_clip.set_source_origin(tt(1, sequence.time_base()))?;
    let track_id = sequence.add_video_track();
    let track = sequence.video_track_mut(track_id).ok_or_else(|| {
        mondrian_core::MondrianError::WorkflowStepFailed {
            step_id: "configure_preview_media_dual_video_layers".to_owned(),
            reason: "new video Track was not retained by the Sequence".to_owned(),
        }
    })?;
    track.add_clip(second_clip)
}

fn canonical_preview_probe_sequence_frame_rate(frame_rate: Rational) -> anyhow::Result<Rational> {
    anyhow::ensure!(
        frame_rate.num > 0 && frame_rate.den > 0,
        "preview probe frame rate must be positive: {frame_rate}"
    );
    let observed = frame_rate.num as f64 / frame_rate.den as f64;
    let candidate = Rational::SEQUENCE_FRAME_RATES
        .iter()
        .copied()
        .min_by(|left, right| {
            let left_distance = (observed - left.num as f64 / left.den as f64).abs();
            let right_distance = (observed - right.num as f64 / right.den as f64).abs();
            left_distance.total_cmp(&right_distance)
        })
        .context("Sequence frame-rate catalog is empty")?;
    let difference = (i128::from(frame_rate.num) * i128::from(candidate.den)
        - i128::from(candidate.num) * i128::from(frame_rate.den))
    .unsigned_abs();
    let relative_denominator = (candidate.num as u128)
        .checked_mul(frame_rate.den as u128)
        .context("preview probe frame-rate tolerance denominator overflow")?;
    let scaled_difference = difference
        .checked_mul(1_000)
        .context("preview probe frame-rate tolerance numerator overflow")?;
    anyhow::ensure!(
        scaled_difference <= relative_denominator,
        "probed frame rate {frame_rate} is not within 0.1% of a supported Sequence rate (nearest {candidate})"
    );
    Ok(candidate)
}

fn probe_external_preview_media_info(video_path: &Path) -> anyhow::Result<MediaInfo> {
    probe_media_info(video_path)
        .with_context(|| format!("probe external preview media {}", video_path.display()))
}

fn summarize_active_sequence_media_color_issues(
    state: &AppState,
) -> anyhow::Result<VideoColorDiagnosticIssueAggregate> {
    let Some(sequence) = state.active_sequence() else {
        return Ok(VideoColorDiagnosticIssueAggregate::default());
    };
    let Some(library) = state.asset_library() else {
        return Ok(VideoColorDiagnosticIssueAggregate::default());
    };

    let mut asset_ids = std::collections::HashSet::new();
    for track in &sequence.video_tracks {
        for clip in &track.clips {
            if let Some(asset_id) = clip.media_asset_id() {
                asset_ids.insert(asset_id);
            }
        }
    }

    let mut aggregate = VideoColorDiagnosticIssueAggregate::default();
    for asset_id in asset_ids {
        let Some(asset) = library.get_asset(asset_id)? else {
            continue;
        };
        let Some(video) = asset.media_probe().and_then(|probe| probe.primary_video()) else {
            continue;
        };
        aggregate.observe(&VideoColorDiagnostic::from_stream(video));
    }

    Ok(aggregate)
}

#[test]
fn preview_color_report_summarizes_legacy_and_gpu_blockers() {
    let diagnostics = PreviewDiagnostics {
        color_composite_plans: 3,
        color_composite_elements: 7,
        color_composite_float_linear: 2,
        color_composite_legacy_rgba8: 1,
        color_composite_legacy_media_transform: 1,
        color_composite_legacy_solid_effect: 2,
        color_stage_gpu_color_stages: 4,
        color_stage_gpu_blockers: 1,
        color_stage_gpu_render_pipeline_blockers: 1,
        color_rgba8_boundary_calls: 3,
        input_color_resolution_override: 2,
        input_color_resolution_data_texture: 13,
        input_color_resolution_detected_metadata: 3,
        input_color_resolution_missing_assume_rec709: 5,
        input_color_resolution_missing_rejected: 11,
        ..PreviewDiagnostics::default()
    };

    let report =
        build_preview_color_health_report(diagnostics.color_health_summary(), "preview-test");

    let summary = report.summary.expect("preview color summary");
    assert_eq!(report.verdict, PreviewColorHealthVerdict::Fail);
    assert_eq!(summary.composite_plans, 3);
    assert_eq!(summary.float_linear_composites, 2);
    assert_eq!(summary.legacy_rgba8_composites, 1);
    assert_eq!(summary.legacy_reason_total, 3);
    assert_eq!(summary.override_count, 2);
    assert_eq!(summary.data_textures, 13);
    assert_eq!(summary.detected_metadata, 3);
    assert_eq!(summary.policy_assumptions, 5);
    assert_eq!(summary.explicit_metadata_or_override, 5);
    assert_eq!(summary.gpu_color_stages, 4);
    assert_eq!(summary.gpu_blockers, 1);
    assert_eq!(
        summary.gpu_blocker_breakdown.render_pipeline_not_prepared,
        1
    );
    assert_eq!(summary.rgba8_boundary_calls, 3);
    assert!(!summary.fully_float_linear);
    assert!(!summary.gpu_path_ready);
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "preview_gpu_color_stage_blocked"));
    assert!(report.root_causes.iter().any(|root| root.code == "legacy_rgba8_composite_path"));
}

#[test]
fn preview_color_report_marks_clean_float_linear_path() {
    let diagnostics = PreviewDiagnostics {
        color_composite_plans: 2,
        color_composite_elements: 2,
        color_composite_float_linear: 2,
        ..PreviewDiagnostics::default()
    };

    let report =
        build_preview_color_health_report(diagnostics.color_health_summary(), "preview-clean");
    let summary = report.summary.expect("preview color summary");

    assert_eq!(report.verdict, PreviewColorHealthVerdict::Pass);
    assert_eq!(summary.legacy_reason_total, 0);
    assert!(summary.fully_float_linear);
    assert!(summary.gpu_path_ready);
}

fn test_complete_perf_decode_success_evidence(
    mut profile: PreviewDecodeAccessModeProfile,
) -> PreviewDecodeAccessModeProfile {
    assert!(profile.frames > 0);
    let work_frames = [
        profile.work_classes.cache_hit.frames,
        profile.work_classes.session_opened.frames,
        profile.work_classes.session_replaced.frames,
        profile.work_classes.forward_steady.frames,
        profile.work_classes.reused_seek.frames,
        profile.work_classes.reused_other.frames,
        profile.work_classes.unclassified.frames,
    ]
    .into_iter()
    .fold(0_u64, u64::saturating_add);
    assert_eq!(work_frames, profile.frames);
    let lifecycle_frames = profile
        .session_opened_frames
        .saturating_add(profile.session_replaced_frames)
        .saturating_add(profile.session_reused_frames)
        .saturating_add(profile.session_bypassed_cache_frames)
        .saturating_add(profile.session_unclassified_frames);
    assert_eq!(lifecycle_frames, profile.frames);

    let queue_histogram_samples = [
        profile.queue_wait_buckets.le_1ms,
        profile.queue_wait_buckets.le_2ms,
        profile.queue_wait_buckets.le_4ms,
        profile.queue_wait_buckets.le_10ms,
        profile.queue_wait_buckets.le_16ms,
        profile.queue_wait_buckets.le_25ms,
        profile.queue_wait_buckets.le_40ms,
        profile.queue_wait_buckets.le_50ms,
        profile.queue_wait_buckets.le_60ms,
        profile.queue_wait_buckets.le_80ms,
        profile.queue_wait_buckets.gt_80ms,
    ]
    .into_iter()
    .fold(0_u64, u64::saturating_add);
    match (profile.queue_wait_samples, queue_histogram_samples) {
        (0, 0) => {
            profile.queue_wait_samples = profile.frames;
            match profile.queue_wait_max_us {
                0..=1_000 => profile.queue_wait_buckets.le_1ms = profile.frames,
                1_001..=2_000 => profile.queue_wait_buckets.le_2ms = profile.frames,
                2_001..=4_000 => profile.queue_wait_buckets.le_4ms = profile.frames,
                4_001..=10_000 => profile.queue_wait_buckets.le_10ms = profile.frames,
                10_001..=16_000 => profile.queue_wait_buckets.le_16ms = profile.frames,
                16_001..=25_000 => profile.queue_wait_buckets.le_25ms = profile.frames,
                25_001..=40_000 => profile.queue_wait_buckets.le_40ms = profile.frames,
                40_001..=50_000 => profile.queue_wait_buckets.le_50ms = profile.frames,
                50_001..=60_000 => profile.queue_wait_buckets.le_60ms = profile.frames,
                60_001..=80_000 => profile.queue_wait_buckets.le_80ms = profile.frames,
                _ => profile.queue_wait_buckets.gt_80ms = profile.frames,
            }
        }
        (0, samples) => profile.queue_wait_samples = samples,
        (samples, histogram_samples) => assert_eq!(samples, histogram_samples),
    }
    assert!(profile.queue_wait_samples >= profile.frames);
    profile
}

#[test]
fn preview_decode_hard_failures_include_failed_report() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_total_duration_us: 80_000,
        decode_max_duration_us: 80_000,
        decode_last_duration_us: 80_000,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            random_access_still: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                total_duration_us: 80_000,
                max_duration_us: 80_000,
                last_duration_us: 80_000,
                session_reused_frames: 1,
                work_classes: PreviewDecodeWorkClassProfiles {
                    reused_other: PreviewDecodeWorkLatencyProfile {
                        frames: 1,
                        total_duration_us: 80_000,
                        max_duration_us: 80_000,
                        latency_buckets: PreviewDecodeWorkLatencyBuckets {
                            le_80ms: 1,
                            ..PreviewDecodeWorkLatencyBuckets::default()
                        },
                    },
                    ..PreviewDecodeWorkClassProfiles::default()
                },
                stage_durations: PreviewDecodeStageDurations {
                    packet_decode_us: 75_000,
                    ..PreviewDecodeStageDurations::default()
                },
                max_frame_stage_durations: PreviewDecodeStageDurations {
                    packet_decode_us: 75_000,
                    ..PreviewDecodeStageDurations::default()
                },
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-random-access-hard-failure-test",
        50_000,
    );

    assert_eq!(report.verdict, PreviewDecodePerformanceVerdict::Fail);
    let failures = preview_decode_hard_failures(&report);
    assert!(failures.contains(&"preview_decode_report_failed"));
    assert!(failures
        .contains(&"preview_decode_random_access_still_reused_other_max_worker_execution_us"));
    assert!(failures.contains(&"preview_decode_work_class_over_budget"));
}

#[test]
fn preview_render_hard_failures_include_checks_and_root_causes() {
    let diagnostics = PreviewDiagnostics {
        render_timed_frames: 1,
        render_total_duration_us: 90_000,
        render_max_duration_us: 90_000,
        render_last_duration_us: 90_000,
        render_stage_durations: crate::app::preview_runtime::PreviewRenderStageDurations {
            cpu_output_boundary_us: 80_000,
            ..crate::app::preview_runtime::PreviewRenderStageDurations::default()
        },
        render_max_frame_stage_durations:
            crate::app::preview_runtime::PreviewRenderStageDurations {
                cpu_output_boundary_us: 80_000,
                ..crate::app::preview_runtime::PreviewRenderStageDurations::default()
            },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_render_performance_report(
        diagnostics.render_performance_summary(50_000),
        "preview-render-hard-failure-test",
        50_000,
    );

    let failures = preview_render_hard_failures(&report);

    assert!(failures.contains(&"preview_render_report_failed"));
    assert!(failures.contains(&"preview_render_max_frame_us"));
    assert!(failures.contains(&"preview_render_frame_over_budget"));
    assert!(failures.contains(&"preview_render_cpu_output_boundary_bound"));
}

#[test]
fn preview_media_decode_access_mode_coverage_requires_scrub_and_still_samples() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            random_access_still: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report_with_required_access_modes(
        diagnostics.decode_performance_summary(50_000),
        "preview-access-mode-coverage-test",
        50_000,
        &[
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        ],
    );

    assert_eq!(
        preview_decode_required_access_mode_failures(&report),
        vec!["preview_decode_scrub_cursor_not_sampled"]
    );
}

#[test]
fn preview_media_decode_access_mode_coverage_passes_with_scrub_and_still_samples() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 2,
        decode_in_process_cpu_frames: 2,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            scrub_cursor: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                bounded_keyframe_seek_strategy_frames: 1,
                forward_decode_budget_frames_max: 48,
                ..PreviewDecodeAccessModeProfile::default()
            },
            random_access_still: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report_with_required_access_modes(
        diagnostics.decode_performance_summary(50_000),
        "preview-access-mode-coverage-test",
        50_000,
        &[
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        ],
    );

    assert!(preview_decode_required_access_mode_failures(&report).is_empty());
}

#[test]
fn preview_media_decode_access_mode_coverage_accepts_mode_local_ring_samples() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_cache_hit_frames: 1,
        decode_playback_session_ring_hit_frames: 1,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: PreviewDecodeAccessModeProfile {
                frames: 1,
                cache_hit_frames: 1,
                playback_session_ring_hit_frames: 1,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report_with_required_access_modes(
        diagnostics.decode_performance_summary(50_000),
        "preview-access-mode-local-ring-coverage-test",
        50_000,
        &[PreviewDecodeAccessMode::PlaybackCursor],
    );

    assert!(preview_decode_required_access_mode_failures(&report).is_empty());
}

#[test]
fn preview_decode_access_mode_queue_wait_failures_are_scoped_by_mode() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 2,
        decode_in_process_cpu_frames: 2,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            scrub_cursor: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                queue_wait_total_us: 70_000,
                queue_wait_max_us: 70_000,
                queue_wait_last_us: 70_000,
                bounded_keyframe_seek_strategy_frames: 1,
                forward_decode_budget_frames_max: 48,
                ..PreviewDecodeAccessModeProfile::default()
            },
            random_access_still: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                queue_wait_total_us: 10_000,
                queue_wait_max_us: 10_000,
                queue_wait_last_us: 10_000,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-interactive-queue-wait-test",
        50_000,
    );

    assert_eq!(
        preview_decode_access_mode_queue_wait_failures(
            &report,
            &[
                PreviewDecodeAccessMode::ScrubCursor,
                PreviewDecodeAccessMode::RandomAccessStillFrame,
            ],
        ),
        vec!["preview_decode_scrub_cursor_queue_wait_over_budget"]
    );
    assert!(preview_decode_access_mode_queue_wait_failures(
        &report,
        &[PreviewDecodeAccessMode::PlaybackCursor],
    )
    .is_empty());
}

#[test]
fn preview_playback_decode_failures_include_required_playback_coverage() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            random_access_still: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report_with_required_access_modes(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-coverage-test",
        50_000,
        &[PreviewDecodeAccessMode::PlaybackCursor],
    );

    let failures = preview_playback_decode_failures(&report);

    assert!(failures.contains(&"preview_decode_playback_cursor_not_sampled"));
    assert!(failures.contains(&"preview_decode_report_failed"));
}

#[test]
fn preview_playback_decode_failures_include_playback_queue_wait_regressions() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_current_queue_wait_max_us: 85_000,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                queue_wait_total_us: 85_000,
                queue_wait_max_us: 85_000,
                queue_wait_last_us: 85_000,
                queue_wait_buckets: PreviewDecodeLatencyBuckets {
                    gt_80ms: 1,
                    ..PreviewDecodeLatencyBuckets::default()
                },
                queue_wait_samples: 1,
                session_reused_frames: 1,
                work_classes: PreviewDecodeWorkClassProfiles {
                    reused_other: PreviewDecodeWorkLatencyProfile {
                        frames: 1,
                        latency_buckets: PreviewDecodeWorkLatencyBuckets {
                            le_10ms: 1,
                            ..PreviewDecodeWorkLatencyBuckets::default()
                        },
                        ..PreviewDecodeWorkLatencyProfile::default()
                    },
                    ..PreviewDecodeWorkClassProfiles::default()
                },
                ..PreviewDecodeAccessModeProfile::default()
            },
            scrub_cursor: PreviewDecodeAccessModeProfile {
                queue_wait_total_us: 90_000,
                queue_wait_max_us: 90_000,
                queue_wait_last_us: 90_000,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-queue-wait-test",
        50_000,
    );

    let failures = preview_playback_decode_failures(&report);

    assert!(failures.contains(&"preview_decode_playback_cursor_queue_wait_over_budget"));
    assert!(!failures.contains(&"preview_decode_scrub_cursor_queue_wait_over_budget"));
}

#[test]
fn preview_playback_decode_failures_ignore_prefetch_only_queue_residency() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_queue_wait_max_us: 850_000,
        decode_prefetch_queue_wait_max_us: 850_000,
        decode_current_queue_wait_max_us: 84,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: PreviewDecodeAccessModeProfile {
                frames: 1,
                in_process_cpu_frames: 1,
                queue_wait_total_us: 84,
                queue_wait_max_us: 84,
                queue_wait_last_us: 84,
                queue_wait_buckets: PreviewDecodeLatencyBuckets {
                    le_1ms: 1,
                    ..PreviewDecodeLatencyBuckets::default()
                },
                queue_wait_samples: 1,
                session_reused_frames: 1,
                work_classes: PreviewDecodeWorkClassProfiles {
                    reused_other: PreviewDecodeWorkLatencyProfile {
                        frames: 1,
                        latency_buckets: PreviewDecodeWorkLatencyBuckets {
                            le_10ms: 1,
                            ..PreviewDecodeWorkLatencyBuckets::default()
                        },
                        ..PreviewDecodeWorkLatencyProfile::default()
                    },
                    ..PreviewDecodeWorkClassProfiles::default()
                },
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-prefetch-queue-test",
        50_000,
    );

    let failures = preview_playback_decode_failures(&report);

    assert!(!failures.contains(&"preview_decode_playback_cursor_queue_wait_over_budget"));
}

#[test]
fn preview_playback_decode_failures_include_sustained_pressure() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: test_complete_perf_decode_success_evidence(
                PreviewDecodeAccessModeProfile {
                    frames: 1,
                    in_process_cpu_frames: 1,
                    session_reused_frames: 1,
                    work_classes: PreviewDecodeWorkClassProfiles {
                        reused_other: PreviewDecodeWorkLatencyProfile {
                            frames: 1,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_10ms: 1,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                            ..PreviewDecodeWorkLatencyProfile::default()
                        },
                        ..PreviewDecodeWorkClassProfiles::default()
                    },
                    ..PreviewDecodeAccessModeProfile::default()
                },
            ),
            ..PreviewDecodeAccessModeProfiles::default()
        },
        playback_schedule: crate::app::preview_runtime::PreviewPlaybackScheduleDiagnostics {
            sustained_pressure_active: true,
            sustained_pressure_events: 1,
            current_late_streak: 2,
            ..crate::app::preview_runtime::PreviewPlaybackScheduleDiagnostics::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-pressure-test",
        50_000,
    );

    let failures = preview_playback_decode_failures(&report);

    assert!(failures.contains(&"preview_decode_playback_sustained_pressure"));
    assert!(!failures.contains(&"preview_decode_report_failed"));
}

#[test]
fn preview_playback_decode_failures_include_locality_regressions() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 2,
        decode_in_process_cpu_frames: 2,
        decode_total_duration_us: 80_000,
        decode_max_duration_us: 45_000,
        decode_last_duration_us: 35_000,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: test_complete_perf_decode_success_evidence(
                PreviewDecodeAccessModeProfile {
                    frames: 2,
                    in_process_cpu_frames: 2,
                    total_duration_us: 80_000,
                    max_duration_us: 45_000,
                    last_duration_us: 35_000,
                    seeked_frames: 2,
                    session_opened_frames: 2,
                    work_classes: PreviewDecodeWorkClassProfiles {
                        session_opened: PreviewDecodeWorkLatencyProfile {
                            frames: 2,
                            total_duration_us: 80_000,
                            max_duration_us: 45_000,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_40ms: 1,
                                le_50ms: 1,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                        },
                        ..PreviewDecodeWorkClassProfiles::default()
                    },
                    decoded_frame_count: 96,
                    max_decoded_frame_count: 48,
                    stage_durations: PreviewDecodeStageDurations {
                        seek_us: 20_000,
                        packet_decode_us: 55_000,
                        ..PreviewDecodeStageDurations::default()
                    },
                    max_frame_stage_durations: PreviewDecodeStageDurations {
                        seek_us: 10_000,
                        packet_decode_us: 30_000,
                        ..PreviewDecodeStageDurations::default()
                    },
                    ..PreviewDecodeAccessModeProfile::default()
                },
            ),
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-locality-test",
        50_000,
    );

    let failures = preview_playback_decode_failures(&report);

    assert!(failures.contains(&"preview_decode_playback_session_not_reused"));
    assert!(failures.contains(&"preview_decode_playback_without_locality"));
    assert!(!failures.contains(&"preview_decode_report_failed"));
}

#[test]
fn preview_playback_decode_failures_allow_non_playback_warnings() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_total_duration_us: 12_000,
        decode_max_duration_us: 12_000,
        decode_last_duration_us: 12_000,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            scrub_cursor: test_complete_perf_decode_success_evidence(
                PreviewDecodeAccessModeProfile {
                    frames: 1,
                    in_process_cpu_frames: 1,
                    total_duration_us: 12_000,
                    max_duration_us: 12_000,
                    last_duration_us: 12_000,
                    session_opened_frames: 1,
                    bounded_keyframe_seek_strategy_frames: 1,
                    forward_decode_budget_frames_max: 48,
                    work_classes: PreviewDecodeWorkClassProfiles {
                        session_opened: PreviewDecodeWorkLatencyProfile {
                            frames: 1,
                            total_duration_us: 12_000,
                            max_duration_us: 12_000,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_16ms: 1,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                        },
                        ..PreviewDecodeWorkClassProfiles::default()
                    },
                    ..PreviewDecodeAccessModeProfile::default()
                },
            ),
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(50_000),
        "preview-non-playback-warn-test",
        50_000,
    );

    assert_eq!(report.verdict, PreviewDecodePerformanceVerdict::Warn);
    assert!(preview_playback_decode_failures(&report).is_empty());
}

#[test]
fn preview_playback_decode_failures_ignore_slow_random_still_startup() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 5,
        decode_in_process_cpu_frames: 5,
        decode_total_duration_us: 160_000,
        decode_max_duration_us: 120_000,
        decode_last_duration_us: 10_000,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: test_complete_perf_decode_success_evidence(
                PreviewDecodeAccessModeProfile {
                    frames: 4,
                    in_process_cpu_frames: 4,
                    total_duration_us: 40_000,
                    max_duration_us: 10_000,
                    last_duration_us: 10_000,
                    session_reused_frames: 4,
                    forward_reused_frames: 4,
                    work_classes: PreviewDecodeWorkClassProfiles {
                        forward_steady: PreviewDecodeWorkLatencyProfile {
                            frames: 4,
                            total_duration_us: 40_000,
                            max_duration_us: 10_000,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_10ms: 4,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                        },
                        ..PreviewDecodeWorkClassProfiles::default()
                    },
                    ..PreviewDecodeAccessModeProfile::default()
                },
            ),
            random_access_still: test_complete_perf_decode_success_evidence(
                PreviewDecodeAccessModeProfile {
                    frames: 1,
                    in_process_cpu_frames: 1,
                    total_duration_us: 120_000,
                    max_duration_us: 120_000,
                    last_duration_us: 120_000,
                    session_opened_frames: 1,
                    work_classes: PreviewDecodeWorkClassProfiles {
                        session_opened: PreviewDecodeWorkLatencyProfile {
                            frames: 1,
                            total_duration_us: 120_000,
                            max_duration_us: 120_000,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_120ms: 1,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                        },
                        ..PreviewDecodeWorkClassProfiles::default()
                    },
                    ..PreviewDecodeAccessModeProfile::default()
                },
            ),
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report_with_required_access_modes(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-scenario-scope-test",
        50_000,
        &[PreviewDecodeAccessMode::PlaybackCursor],
    );

    assert_ne!(report.verdict, PreviewDecodePerformanceVerdict::Fail);
    assert!(preview_playback_decode_failures(&report).is_empty());
}

#[test]
fn preview_playback_decode_failures_ignore_one_session_open_tail_when_p95_is_healthy() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 101,
        decode_in_process_cpu_frames: 101,
        decode_total_duration_us: 1_120_000,
        decode_max_duration_us: 120_000,
        decode_last_duration_us: 10_000,
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: test_complete_perf_decode_success_evidence(
                PreviewDecodeAccessModeProfile {
                    frames: 101,
                    in_process_cpu_frames: 101,
                    total_duration_us: 1_120_000,
                    max_duration_us: 120_000,
                    last_duration_us: 10_000,
                    latency_buckets: PreviewDecodeLatencyBuckets {
                        le_10ms: 100,
                        gt_80ms: 1,
                        ..PreviewDecodeLatencyBuckets::default()
                    },
                    session_opened_frames: 1,
                    session_reused_frames: 100,
                    forward_reused_frames: 100,
                    work_classes: PreviewDecodeWorkClassProfiles {
                        session_opened: PreviewDecodeWorkLatencyProfile {
                            frames: 1,
                            total_duration_us: 120_000,
                            max_duration_us: 120_000,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_120ms: 1,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                        },
                        forward_steady: PreviewDecodeWorkLatencyProfile {
                            frames: 100,
                            total_duration_us: 1_000_000,
                            max_duration_us: 10_000,
                            latency_buckets: PreviewDecodeWorkLatencyBuckets {
                                le_10ms: 100,
                                ..PreviewDecodeWorkLatencyBuckets::default()
                            },
                        },
                        ..PreviewDecodeWorkClassProfiles::default()
                    },
                    ..PreviewDecodeAccessModeProfile::default()
                },
            ),
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let report = build_preview_decode_performance_report_with_required_access_modes(
        diagnostics.decode_performance_summary(50_000),
        "preview-playback-session-open-tail-test",
        50_000,
        &[PreviewDecodeAccessMode::PlaybackCursor],
    );

    assert_ne!(report.verdict, PreviewDecodePerformanceVerdict::Fail);
    assert!(preview_playback_decode_failures(&report).is_empty());
}

#[test]
fn preview_perf_report_serializes_color_report() {
    let diagnostics = PreviewDiagnostics {
        decode_successes: 1,
        decode_in_process_cpu_frames: 1,
        decode_total_duration_us: 80_000,
        decode_max_duration_us: 80_000,
        decode_last_duration_us: 80_000,
        decode_seeked_frames: 1,
        decode_decoded_frame_count: 24,
        decode_max_decoded_frame_count: 24,
        decode_stage_durations: PreviewDecodeStageDurations {
            packet_decode_us: 70_000,
            seek_us: 5_000,
            swscale_us: 4_000,
            rgba_copy_us: 1_000,
            ..PreviewDecodeStageDurations::default()
        },
        decode_max_frame_stage_durations: PreviewDecodeStageDurations {
            packet_decode_us: 70_000,
            seek_us: 5_000,
            swscale_us: 4_000,
            rgba_copy_us: 1_000,
            ..PreviewDecodeStageDurations::default()
        },
        render_timed_frames: 1,
        render_total_duration_us: 90_000,
        render_max_duration_us: 90_000,
        render_last_duration_us: 90_000,
        render_stage_durations: crate::app::preview_runtime::PreviewRenderStageDurations {
            resolve_us: 2_000,
            final_cache_lookup_us: 100,
            working_prepare_us: 5_000,
            cpu_composite_us: 20_000,
            cpu_output_boundary_us: 60_000,
            frame_packaging_us: 2_900,
        },
        render_max_frame_stage_durations:
            crate::app::preview_runtime::PreviewRenderStageDurations {
                resolve_us: 2_000,
                final_cache_lookup_us: 100,
                working_prepare_us: 5_000,
                cpu_composite_us: 20_000,
                cpu_output_boundary_us: 60_000,
                frame_packaging_us: 2_900,
            },
        color_composite_plans: 1,
        color_composite_elements: 1,
        color_composite_float_linear: 1,
        color_stage_total_stages: 1,
        color_stage_cpu_output_stages: 1,
        ..PreviewDiagnostics::default()
    };
    let preview_decode_report = build_preview_decode_performance_report(
        diagnostics.decode_performance_summary(PREVIEW_DECODE_DEFAULT_SLOW_FRAME_BUDGET_US),
        "preview-color-health-test",
        PREVIEW_DECODE_DEFAULT_SLOW_FRAME_BUDGET_US,
    );
    let preview_render_report = build_preview_render_performance_report(
        diagnostics.render_performance_summary(PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US),
        "preview-color-health-test",
        PREVIEW_RENDER_DEFAULT_SLOW_FRAME_BUDGET_US,
    );
    let decode_failure_codes = preview_decode_hard_failures(&preview_decode_report);
    let render_failure_codes = preview_render_hard_failures(&preview_render_report);
    let report = PreviewMediaPerfReport {
        scenario: "preview-color-health-test",
        frames: 1,
        cache_iterations: 1,
        headless_gpu: HeadlessViewerGpuExecutionSummary::default(),
        media_color_issues: VideoColorDiagnosticIssueAggregate {
            diagnostics: 1,
            diagnostics_with_executable_color_space: 1,
            method_cicp_tags: 1,
            confidence_high: 1,
            diagnostics_with_raw_cicp_metadata: 1,
            ..VideoColorDiagnosticIssueAggregate::default()
        },
        preview_diagnostics: diagnostics,
        preview_color_report: build_preview_color_health_report(
            diagnostics.color_health_summary(),
            "preview-color-health-test",
        ),
        decode_failure_codes,
        render_failure_codes,
        preview_decode_report,
        preview_render_report: Some(preview_render_report),
        owner_closure: None,
        cases: Vec::new(),
    };

    let json = serde_json::to_value(&report).expect("serialize report");

    assert_eq!(
        json["preview_color_report"]["summary"]["fully_float_linear"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        json["preview_color_report"]["summary"]["gpu_path_ready"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        json["preview_color_report"]["summary"]["gpu_blocker_breakdown"]
            ["render_pipeline_not_prepared"],
        0
    );
    assert_eq!(
        json["preview_color_report"]["summary"]["legacy_breakdown"]["media_transform"],
        0
    );
    assert_eq!(json["media_color_issues"]["diagnostics"], 1);
    assert_eq!(json["media_color_issues"]["method_cicp_tags"], 1);
    assert_eq!(json["preview_color_report"]["verdict"], "Pass");
    assert!(json["decode_failure_codes"]
        .as_array()
        .expect("decode failure codes")
        .iter()
        .any(|code| code == "preview_decode_codec_or_gop_bound"));
    assert!(json["render_failure_codes"]
        .as_array()
        .expect("render failure codes")
        .iter()
        .any(|code| code == "preview_render_cpu_output_boundary_bound"));
    assert_eq!(json["preview_decode_report"]["verdict"], "Fail");
    assert_eq!(
        json["preview_decode_report"]["summary"]["primary_bottleneck"],
        "PacketDecode"
    );
    assert_eq!(
        json["preview_decode_report"]["summary"]["stage_durations"]["packet_decode_us"],
        70_000
    );
    assert!(json["preview_decode_report"]["root_causes"]
        .as_array()
        .expect("root causes")
        .iter()
        .any(|root| root["code"] == "preview_decode_codec_or_gop_bound"));
    assert_eq!(json["preview_render_report"]["verdict"], "Fail");
    assert_eq!(
        json["preview_render_report"]["summary"]["primary_bottleneck"],
        "CpuOutputBoundary"
    );
    assert_eq!(
        json["preview_render_report"]["summary"]["stage_durations"]["cpu_output_boundary_us"],
        60_000
    );
    assert!(json["preview_render_report"]["root_causes"]
        .as_array()
        .expect("render root causes")
        .iter()
        .any(|root| root["code"] == "preview_render_cpu_output_boundary_bound"));
    assert!(json.get("preview_color_health").is_none());
    assert!(json.get("preview_color_health_budget").is_none());
    assert!(json.get("preview_color_health_passed").is_none());
    assert!(json.get("preview_color_health_failures").is_none());
}

#[test]
fn preview_color_report_reports_failures() {
    let report = build_preview_color_health_report(
        Some(PreviewColorHealthSummary {
            policy_rejections: 1,
            gpu_blockers: 2,
            transfer_stages: 3,
            legacy_reason_total: 4,
            fully_float_linear: false,
            gpu_path_ready: false,
            ..PreviewColorHealthSummary::default()
        }),
        "preview-ci",
    );

    assert_eq!(report.verdict, PreviewColorHealthVerdict::Fail);
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "input_color_policy_rejected_source"));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "preview_gpu_color_stage_blocked"));
    assert!(report
        .root_causes
        .iter()
        .any(|root| root.code == "preview_transfer_stage_present"));
    assert!(report.root_causes.iter().any(|root| root.code == "legacy_rgba8_composite_path"));

    let missing = build_preview_color_health_report(None, "preview-missing");
    assert_eq!(missing.verdict, PreviewColorHealthVerdict::Fail);
    assert!(missing
        .root_causes
        .iter()
        .any(|root| root.code == "missing_preview_color_evidence"));
}

#[test]
fn app_ui_scale_color_gate_rejects_each_failed_report() {
    let pass = build_preview_color_health_report(
        Some(PreviewColorHealthSummary {
            fully_float_linear: true,
            gpu_path_ready: true,
            ..PreviewColorHealthSummary::default()
        }),
        "app-ui-pass",
    );
    let missing = build_preview_color_health_report(None, "app-ui-missing");
    let invalid = build_preview_color_health_report(
        Some(PreviewColorHealthSummary {
            policy_rejections: 1,
            fully_float_linear: true,
            gpu_path_ready: true,
            ..PreviewColorHealthSummary::default()
        }),
        "app-ui-invalid",
    );

    assert!(app_ui_scale_color_gate_failures(&pass, &pass).is_empty());
    assert_eq!(
        app_ui_scale_color_gate_failures(&missing, &pass),
        ["preview"]
    );
    assert_eq!(
        app_ui_scale_color_gate_failures(&pass, &invalid),
        ["playback"]
    );
}

#[test]
fn viewer_gpu_output_budget_smoke_report_serializes_health_report() {
    let jsonl = r#"
{"health":{"status":"Waiting"},"health_counts":{"no_invocation":0,"waiting":1,"blocked":0,"failed":0,"rejected":0,"degraded":0,"ready":0}}
{"health":{"status":"Ready"},"health_counts":{"no_invocation":0,"waiting":1,"blocked":0,"failed":0,"rejected":0,"degraded":0,"ready":1},"last_frame_context":{"sequence_id":"seq","frame":12,"width":1280,"height":720,"external_texture_key":"key","output_target":"Display","output_color_space":"Srgb","tone_map":false}}
"#;

    let report = viewer_gpu_output_budget_report_from_jsonl(
        VIEWER_GPU_OUTPUT_BUDGET_SCENARIO,
        "target/perf/viewer-gpu-output.jsonl",
        jsonl,
        &ViewerGpuOutputBudget {
            max_missing_runtime_reports: u64::MAX,
            max_missing_stage_reports: u64::MAX,
            max_ready_records_missing_preview_candidate_context: u64::MAX,
            max_preview_candidate_id_regressions: u64::MAX,
            ..ViewerGpuOutputBudget::default()
        },
    )
    .expect("viewer GPU output budget report");
    let json = serde_json::to_value(&report).expect("serialize viewer GPU output budget report");

    assert_eq!(json["scenario"], "viewer_gpu_output_budget");
    assert_eq!(json["report"]["schema_version"], 1);
    assert_eq!(json["report"]["profile"], "viewer_gpu_output_budget");
    assert_eq!(
        json["report"]["source_path"],
        "target/perf/viewer-gpu-output.jsonl"
    );
    assert_eq!(json["report"]["verdict"], "Pass");
    assert!(json.get("summary").is_none());
    assert!(json.get("health_report").is_none());
    assert!(json.get("source_path").is_none());
    assert_eq!(json["report"]["summary"]["passed"], true);
    assert_eq!(json["report"]["summary"]["records"], 2);
    assert_eq!(json["report"]["summary"]["budget"]["min_records"], 1);
    assert_eq!(json["report"]["summary"]["counts"]["ready"], 1);
    assert_eq!(json["report"]["summary"]["counts"]["waiting"], 1);
    assert_eq!(json["report"]["summary"]["display_issues"]["total"], 0);
    assert_eq!(
        json["report"]["summary"]["display_contract_refreshes"]["total"],
        0
    );
    assert_eq!(
        json["report"]["summary"]["display_issue_refresh_correlations"]["total"],
        0
    );
    assert_eq!(
        json["report"]["summary"]["budget"]["max_display_contract_refreshes"],
        u64::MAX
    );
    assert_eq!(
        json["report"]["summary"]["budget"]["max_hdr_output_requires_hdr_surface"],
        0
    );
    assert_eq!(
        json["report"]["summary"]["budget"]["max_display_payload_blockers"],
        0
    );
    assert_eq!(
        json["report"]["summary"]["budget"]["max_color_rejections"],
        0
    );
    assert_eq!(json["report"]["summary"]["color_rejections"], 0);
    assert_eq!(
        json["report"]["summary"]["reported_counts_match_replay"],
        true
    );
    assert_eq!(json["report"]["summary"]["last_frame_context"]["frame"], 12);
}

#[test]
fn viewer_gpu_output_display_baseline_budget_defaults_to_refresh_headroom() {
    let _lock = perf_lock().lock().expect("perf lock");
    let key = "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_CONTRACT_REFRESHES";
    let previous = std::env::var(key).ok();

    unsafe {
        std::env::remove_var(key);
    }

    let budget = viewer_gpu_output_display_baseline_budget_from_env();
    assert_eq!(budget.max_display_contract_refreshes, 2);
    assert_eq!(budget.max_display_issue_refresh_correlations, 0);
    assert_eq!(budget.max_display_tone_map_headroom_changes, 0);
    assert_eq!(budget.max_available_surface_format_changes, 0);
    assert_eq!(budget.max_format_color_space_changes, 0);
    assert_eq!(budget.max_present_mode_changes, 0);
    assert_eq!(budget.max_alpha_mode_changes, 0);

    match previous {
        Some(value) => unsafe {
            std::env::set_var(key, value);
        },
        None => unsafe {
            std::env::remove_var(key);
        },
    }
}

#[test]
fn viewer_gpu_output_budget_from_env_reads_reason_thresholds() {
    let _lock = perf_lock().lock().expect("perf lock");
    let keys = [
        "MONDRIAN_VIEWER_GPU_OUTPUT_MIN_RECORDS",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MIN_READY",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_FAILED",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_BLOCKED",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_REJECTED",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DEGRADED",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_WAITING",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_ISSUES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_HDR_OUTPUT_REQUIRES_HDR_SURFACE",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_OUTPUT_COLOR_SPACE_REQUIRES_SURFACE_COLOR_SPACE",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_RECONFIGURE_BLOCKED_BY_PAYLOAD",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNSUPPORTED_PRESENTATION_INTENT",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNSUPPORTED_SURFACE_CONTRACT",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNKNOWN_DISPLAY_ISSUES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_CONTRACT_REFRESHES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_ISSUE_REFRESH_CORRELATIONS",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_TONE_MAP_HEADROOM_CHANGES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_AVAILABLE_SURFACE_FORMAT_CHANGES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_FORMAT_COLOR_SPACE_CHANGES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_PRESENT_MODE_CHANGES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_ALPHA_MODE_CHANGES",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_PAYLOAD_BLOCKERS",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_COLOR_REJECTIONS",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_MISSING_RUNTIME_REPORTS",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_MISSING_STAGE_REPORTS",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_READY_RECORDS_MISSING_PREVIEW_CANDIDATE_CONTEXT",
        "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_PREVIEW_CANDIDATE_ID_REGRESSIONS",
    ];
    let previous = keys
        .iter()
        .map(|key| ((*key).to_owned(), std::env::var(key).ok()))
        .collect::<Vec<_>>();

    unsafe {
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MIN_RECORDS", "3");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MIN_READY", "4");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_FAILED", "5");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_BLOCKED", "6");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_REJECTED", "7");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DEGRADED", "8");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_WAITING", "9");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_ISSUES", "10");
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_HDR_OUTPUT_REQUIRES_HDR_SURFACE",
            "11",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_OUTPUT_COLOR_SPACE_REQUIRES_SURFACE_COLOR_SPACE",
            "12",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_RECONFIGURE_BLOCKED_BY_PAYLOAD",
            "13",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNSUPPORTED_PRESENTATION_INTENT",
            "14",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNSUPPORTED_SURFACE_CONTRACT",
            "15",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_OS_DISPLAY_PROFILE_UNSUPPORTED",
            "30",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_UNKNOWN_DISPLAY_ISSUES",
            "16",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_CONTRACT_REFRESHES",
            "17",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_ISSUE_REFRESH_CORRELATIONS",
            "18",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_TONE_MAP_HEADROOM_CHANGES",
            "19",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_AVAILABLE_SURFACE_FORMAT_CHANGES",
            "20",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_FORMAT_COLOR_SPACE_CHANGES",
            "21",
        );
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_PRESENT_MODE_CHANGES", "22");
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_ALPHA_MODE_CHANGES", "23");
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_DISPLAY_PAYLOAD_BLOCKERS",
            "24",
        );
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_COLOR_REJECTIONS", "25");
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_MISSING_RUNTIME_REPORTS",
            "26",
        );
        std::env::set_var("MONDRIAN_VIEWER_GPU_OUTPUT_MAX_MISSING_STAGE_REPORTS", "27");
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_READY_RECORDS_MISSING_PREVIEW_CANDIDATE_CONTEXT",
            "28",
        );
        std::env::set_var(
            "MONDRIAN_VIEWER_GPU_OUTPUT_MAX_PREVIEW_CANDIDATE_ID_REGRESSIONS",
            "29",
        );
    }

    let budget = viewer_gpu_output_budget_from_env();

    for (key, value) in previous {
        unsafe {
            if let Some(value) = value {
                std::env::set_var(key, value);
            } else {
                std::env::remove_var(key);
            }
        }
    }

    assert_eq!(
        budget,
        ViewerGpuOutputBudget {
            min_records: 3,
            min_ready: 4,
            max_failed: 5,
            max_blocked: 6,
            max_rejected: 7,
            max_degraded: 8,
            max_waiting: 9,
            max_display_issues: 10,
            max_hdr_output_requires_hdr_surface: 11,
            max_output_color_space_requires_surface_color_space: 12,
            max_reconfigure_blocked_by_payload: 13,
            max_unsupported_presentation_intent: 14,
            max_unsupported_surface_contract: 15,
            max_os_display_profile_unsupported: 30,
            max_unknown_display_issues: 16,
            max_display_contract_refreshes: 17,
            max_display_issue_refresh_correlations: 18,
            max_display_tone_map_headroom_changes: 19,
            max_available_surface_format_changes: 20,
            max_format_color_space_changes: 21,
            max_present_mode_changes: 22,
            max_alpha_mode_changes: 23,
            max_display_payload_blockers: 24,
            max_color_rejections: 25,
            max_missing_runtime_reports: 26,
            max_missing_stage_reports: 27,
            max_ready_records_missing_preview_candidate_context: 28,
            max_preview_candidate_id_regressions: 29,
        }
    );
}

#[test]
fn external_playback_gates_fail_on_decode_queue_or_visibility_regression() {
    let readiness = PreviewReadinessCounts {
        ready: 10,
        stale: 4,
        loading: 2,
        unavailable: 4,
        ..PreviewReadinessCounts::default()
    };
    let report = preview_decode_report_with_playback_p95(80_000, 12_000);

    let evidence = PlaybackEvidenceCollector::default().report();
    let diagnostics = PreviewDiagnostics {
        decode_current_queue_wait_max_us: 12_000,
        ..PreviewDiagnostics::default()
    };
    let gpu = passing_headless_gpu_summary(20);
    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &report,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert!(!gates.passed);
    assert_eq!(gates.visible_frames, 14);
    assert_eq!(gates.min_visible_frames, 19);
    assert_eq!(
        gates.failures,
        vec![
            "playback_decode_p95",
            "playback_queue_wait_p95",
            "visible_frame_ratio",
            "current_ready_ratio"
        ]
    );
}

#[test]
fn external_playback_gates_pass_when_real_media_thresholds_hold() {
    let readiness = PreviewReadinessCounts {
        ready: 18,
        stale: 1,
        loading: 1,
        ..PreviewReadinessCounts::default()
    };
    let report = preview_decode_report_with_playback_p95(25_000, 4_000);

    let evidence = PlaybackEvidenceCollector::default().report();
    let diagnostics = PreviewDiagnostics {
        // A cold session-open outlier remains visible in cumulative diagnostics,
        // but must not be charged to the steady playback queue-wait percentile.
        decode_current_queue_wait_max_us: 250_000,
        ..PreviewDiagnostics::default()
    };
    let gpu = passing_headless_gpu_summary(20);
    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &report,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert!(gates.passed);
    assert!(gates.failures.is_empty());
    assert_eq!(gates.playback_queue_wait_p95_observed_us, 4_000);
}

#[test]
fn external_playback_gates_classify_prepared_successor_executions_separately_from_presentation() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let mut gpu = passing_headless_gpu_summary(20);
    gpu.published_rendered_frames = 1;
    gpu.prepared_successor_frames = 19;

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert!(gates.passed);
    assert!(gates.failures.is_empty());
    assert_eq!(gates.gpu_published_rendered_frames, 1);
    assert_eq!(gates.gpu_prepared_successor_frames, 19);
    assert_eq!(gates.gpu_presented_unique_frame_completions, 20);
}

#[test]
fn external_playback_gates_fail_closed_when_decode_or_queue_p95_evidence_is_missing() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let gpu = passing_headless_gpu_summary(20);

    for (missing_code, expected_failure) in [
        (
            "preview_decode_playback_cursor_forward_steady_p95_worker_execution_us",
            "playback_decode_p95",
        ),
        (
            "preview_decode_playback_cursor_queue_wait_p95_us",
            "playback_queue_wait_p95",
        ),
    ] {
        let mut report = preview_decode_report_with_playback_p95(25_000, 4_000);
        report.checks.retain(|check| check.code != missing_code);
        let gates = evaluate_external_playback_gates(
            &readiness,
            &gpu,
            20,
            33_000,
            &report,
            &diagnostics,
            &evidence,
            40_000,
            10_000,
            95,
            9_000,
        );

        assert!(!gates.passed, "missing check {missing_code} passed");
        assert!(gates.failures.contains(&expected_failure));
    }
}

#[test]
fn external_playback_gates_require_observed_gpu_completion_for_every_render() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let mut gpu = passing_headless_gpu_summary(20);
    gpu.gpu_completion_observed_frames = 19;

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(gates.failures, vec!["viewer_gpu_completion_coverage"]);
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_do_not_treat_repeated_stale_frames_as_current_ready() {
    let readiness = PreviewReadinessCounts {
        ready: 2,
        stale: 18,
        ..PreviewReadinessCounts::default()
    };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let mut gpu = passing_headless_gpu_summary(20);
    gpu.presented_demand_completions = 2;
    gpu.presented_unique_frame_completions = 2;

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(gates.visible_frames, 20);
    assert_eq!(gates.ready_frames, 2);
    assert_eq!(gates.min_ready_frames, 18);
    assert_eq!(
        gates.failures,
        vec!["current_ready_ratio", "viewer_gpu_publication_coverage"]
    );
    assert!(!gates.passed);
}

#[test]
fn external_playback_window_excludes_startup_publications_from_ready_coverage() {
    let readiness = PreviewReadinessCounts { ready: 19, stale: 1, ..Default::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let mut evidence = PlaybackEvidenceCollector::default().report();
    evidence.demand_count = 21;
    evidence.deliveries.ready = 21;
    let mut gpu = passing_headless_gpu_summary(21);
    gpu.window_presented_unique_frame_completions = Some(19);
    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_950,
    );
    assert_eq!(gates.ready_frames, 19);
    assert_eq!(gates.ready_basis_points, 9_500);
    assert!(gates.failures.contains(&"current_ready_ratio"));
    assert!(gates.failures.contains(&"viewer_gpu_publication_coverage"));
}

#[test]
fn external_playback_gates_use_exact_presentation_over_transient_polling_and_supersession() {
    let readiness = PreviewReadinessCounts {
        ready: 19,
        stale: 1,
        ..PreviewReadinessCounts::default()
    };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let mut evidence = PlaybackEvidenceCollector::default().report();
    evidence.demand_count = 20;
    evidence.deliveries.ready = 18;
    let gpu = passing_headless_gpu_summary(20);

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_950,
    );

    assert!(gates.passed);
    assert_eq!(gates.ready_frames, 20);
    assert!(gates.failures.is_empty());
}

#[test]
fn external_playback_gates_do_not_treat_released_gpu_work_as_published() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let mut gpu = passing_headless_gpu_summary(20);
    gpu.published_rendered_frames = 0;
    gpu.released_rendered_frames = 20;
    gpu.published_output_observations = 0;
    gpu.presented_demand_completions = 0;
    gpu.presented_unique_frame_completions = 0;

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(gates.failures, vec!["viewer_gpu_publication_coverage"]);
    assert_eq!(gates.gpu_rendered_frames, 20);
    assert_eq!(gates.gpu_released_rendered_frames, 20);
    assert_eq!(gates.gpu_presented_demand_completions, 0);
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_require_unique_frame_publication_coverage() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let mut gpu = passing_headless_gpu_summary(20);
    gpu.presented_demand_completions = 40;
    gpu.presented_unique_frame_completions = 1;

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(gates.gpu_presented_demand_completions, 40);
    assert_eq!(gates.gpu_presented_unique_frame_completions, 1);
    assert_eq!(gates.failures, vec!["viewer_gpu_publication_coverage"]);
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_fail_closed_on_temporal_mismatch_or_clock_skip() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics {
        decode_access_mode_profiles: PreviewDecodeAccessModeProfiles {
            playback_cursor: PreviewDecodeAccessModeProfile {
                temporal_approximation_frames: 1,
                temporal_mismatch_failures: 1,
                ..PreviewDecodeAccessModeProfile::default()
            },
            ..PreviewDecodeAccessModeProfiles::default()
        },
        ..PreviewDiagnostics::default()
    };
    let mut evidence = PlaybackEvidenceCollector::default().report();
    evidence.clock_frame_advances.advanced_frames = 21;
    evidence.clock_frame_advances.skipped_intermediate_frames = 1;
    let gpu = passing_headless_gpu_summary(20);

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(
        gates.failures,
        vec![
            "playback_temporal_approximation",
            "playback_temporal_mismatch",
            "clock_skipped_intermediate_frames"
        ]
    );
    assert_eq!(gates.playback_temporal_approximation_frames, 1);
    assert_eq!(gates.playback_temporal_mismatch_failures, 1);
    assert_eq!(gates.clock_skipped_intermediate_frames, 1);
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_require_real_gpu_execution_without_readback_or_blockers() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let diagnostics = PreviewDiagnostics::default();
    let evidence = PlaybackEvidenceCollector::default().report();
    let gpu = HeadlessViewerGpuExecutionSummary {
        stage_diagnostics: RenderColorStageDiagnostics {
            readback_stages: 1,
            gpu_blockers: 1,
            ..RenderColorStageDiagnostics::default()
        },
        ..HeadlessViewerGpuExecutionSummary::default()
    };

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(
        gates.failures,
        vec![
            "viewer_gpu_execution_missing",
            "viewer_gpu_publication_coverage",
            "viewer_gpu_readback",
            "viewer_gpu_blockers",
            "viewer_gpu_execution_p95"
        ]
    );
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_fail_on_sustained_phase_or_audio_but_allow_bounded_eviction() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let mut evidence = PlaybackEvidenceCollector::default().report();
    evidence.delivery_phase_error.audio_device.proven_error.p95_us = 25_000;
    evidence.audio_underrun_recoveries = 1;
    evidence.evicted_event_count = 1;

    let diagnostics = PreviewDiagnostics::default();
    let gpu = passing_headless_gpu_summary(20);
    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(
        gates.failures,
        vec!["delivery_phase_error", "audio_underrun_recovery"]
    );
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_fail_on_cpu_frame_store_budget_or_admission() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let evidence = PlaybackEvidenceCollector::default().report();
    let diagnostics = PreviewDiagnostics {
        frame_store: mondrian_playback::PreviewFrameStoreDiagnostics {
            media_reserved_bytes: 101,
            media_byte_budget: 100,
            media_aggregate_reserved_bytes: 120,
            media_aggregate_byte_high_water: 120,
            current_media_working_set_byte_limit: 100,
            media_aggregate_hard_byte_limit: 100,
            viewer_reserved_bytes: 80,
            viewer_byte_budget: 100,
            pinned_viewer_bytes: 120,
            media_oversize_rejections: 1,
            ..mondrian_playback::PreviewFrameStoreDiagnostics::default()
        },
        ..PreviewDiagnostics::default()
    };
    let gpu = passing_headless_gpu_summary(20);

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert_eq!(
        gates.failures,
        vec![
            "cpu_frame_store_budget",
            "cpu_frame_store_oversize_rejection"
        ]
    );
    assert!(!gates.cpu_frame_store_within_budget);
    assert_eq!(gates.cpu_frame_store_oversize_rejections, 1);
    assert!(!gates.passed);
}

#[test]
fn external_playback_gates_allow_bounded_active_prefetch_reservations() {
    let readiness = PreviewReadinessCounts { ready: 20, ..PreviewReadinessCounts::default() };
    let decode = preview_decode_report_with_playback_p95(25_000, 4_000);
    let evidence = PlaybackEvidenceCollector::default().report();
    let diagnostics = PreviewDiagnostics {
        frame_store: mondrian_playback::PreviewFrameStoreDiagnostics {
            media_work_reservations: 4,
            media_prefetch_work_reservations: 4,
            media_work_reserved_bytes: 40_000_000,
            media_aggregate_reserved_bytes: 390_000_000,
            media_aggregate_byte_high_water: 390_000_000,
            media_byte_budget: 402_653_184,
            media_aggregate_hard_byte_limit: 1_073_741_824,
            current_media_working_set_byte_limit: 1_073_741_824,
            viewer_byte_budget: 201_326_592,
            ..mondrian_playback::PreviewFrameStoreDiagnostics::default()
        },
        ..PreviewDiagnostics::default()
    };
    let gpu = passing_headless_gpu_summary(20);

    let gates = evaluate_external_playback_gates(
        &readiness,
        &gpu,
        20,
        33_000,
        &decode,
        &diagnostics,
        &evidence,
        40_000,
        10_000,
        95,
        9_000,
    );

    assert!(gates.cpu_frame_store_within_budget);
    assert!(!gates.failures.contains(&"cpu_frame_store_budget"));
}

fn passing_headless_gpu_summary(frames: usize) -> HeadlessViewerGpuExecutionSummary {
    HeadlessViewerGpuExecutionSummary {
        rendered_frames: frames,
        gpu_completion_observed_frames: frames,
        published_rendered_frames: frames,
        published_output_observations: frames,
        presented_demand_completions: frames,
        presented_unique_frame_completions: frames,
        wall_duration_samples_us: vec![1_000; frames],
        record_submit_samples_us: vec![400; frames],
        completion_wait_samples_us: vec![600; frames],
        gpu_duration_samples_us: vec![500; frames],
        recorded_gpu_timestamp_tokens: (0..frames as u64).collect(),
        stage_diagnostics: RenderColorStageDiagnostics {
            total_stages: frames as u64,
            gpu_color_stages: frames as u64,
            ..RenderColorStageDiagnostics::default()
        },
        ..HeadlessViewerGpuExecutionSummary::default()
    }
}

fn preview_decode_report_with_playback_p95(
    playback_decode_p95_us: u64,
    playback_queue_wait_p95_us: u64,
) -> PreviewDecodePerformanceReport {
    PreviewDecodePerformanceReport {
        schema_version: PREVIEW_DECODE_PERFORMANCE_REPORT_SCHEMA_VERSION,
        profile: "test".to_owned(),
        verdict: PreviewDecodePerformanceVerdict::Pass,
        required_access_modes: vec![PreviewDecodeAccessMode::PlaybackCursor],
        policy: PreviewDecodePerformancePolicy {
            work_budgets: Vec::new(),
            queue_wait_budget_us: 10_000,
            session_churn_grace_frames: 2,
            max_session_churn_basis_points: 2_500,
        },
        summary: None,
        checks: vec![
            PreviewDecodePerformanceCheck {
                area: PreviewDecodePerformanceArea::AccessMode,
                code: "preview_decode_playback_cursor_forward_steady_p95_worker_execution_us",
                severity: PreviewDecodePerformanceSeverity::Pass,
                observed: playback_decode_p95_us,
                limit: Some(40_000),
            },
            PreviewDecodePerformanceCheck {
                area: PreviewDecodePerformanceArea::AccessMode,
                code: "preview_decode_playback_cursor_queue_wait_p95_us",
                severity: PreviewDecodePerformanceSeverity::Pass,
                observed: playback_queue_wait_p95_us,
                limit: Some(10_000),
            },
        ],
        root_causes: Vec::new(),
        actions: Vec::new(),
    }
}

fn paint_command_count(
    root: &AppUiAppRoot,
    theme: &mondrian_ui_theme::Theme,
    bounds: Rect,
) -> usize {
    let mut encoder = DrawEncoder::new();
    TreeWalker::paint_clipped(root, &mut encoder, theme, bounds, 1.0);
    encoder.finish().len()
}
