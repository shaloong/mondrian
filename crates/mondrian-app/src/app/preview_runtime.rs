//! UI-independent production Preview composition root.
//!
//! The Runtime composes Timeline execution, media-source/task, Viewer-plan,
//! CPU/GPU execution, asset-library/proxy side effects, diagnostics, and final
//! application presentation state. Window and Headless Adapters only register
//! their usable GPU output and project the resulting state.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::app::native_video_import::PlaybackHardwareDecodeAdmission;
#[cfg(test)]
use crate::app::native_video_import::PreviewHardwareDecodeAdmissionBlocker;
use crate::app::playback_preview::{
    PlaybackPreviewAdapter, PreviewTransportIntent, PreviewVideoPreroll, PreviewWorkPoll,
};
use crate::app::preview_access_mode::{
    media_preview_access_mode_for_intent, media_preview_frame_work_class,
    media_preview_viewer_access_intent, media_preview_worker_count, media_preview_worker_lane,
    MediaPreviewCancelReason, MediaPreviewExistingWorkBinding, MediaPreviewJob,
    MediaPreviewJobQueueDiagnostics, MediaPreviewJobQueueSender, MediaPreviewKey,
    MediaPreviewRequestPriority, MediaPreviewRequestStatus, MediaPreviewScheduler,
    MediaPreviewSchedulerDiagnostics, MediaPreviewWorkerLane,
};
#[cfg(test)]
use crate::app::preview_access_mode::{
    media_preview_cancel_reason_at_logical_observation,
    media_preview_cancel_reason_for_test_observation,
    media_preview_cancel_request_to_logical_observation_us, MediaPreviewJobEnqueueStatus,
    MEDIA_PREVIEW_PREFETCH_DECODE_BUDGET_US,
};
#[cfg(test)]
use crate::app::preview_cpu_execution::{
    composite_resolved_preview, composite_resolved_preview_working,
};
use crate::app::preview_cpu_execution::{
    composite_resolved_preview_with_signal_monitoring, output_boundary_from_color_context,
    present_preview_working_with_signal_monitoring, PreviewCompositeOutput,
    PreviewCpuExecutionDurations, PreviewWorkingCompositeOutput,
};
use crate::app::preview_cpu_fallback_task::{
    PreviewCpuFallbackCompletion, PreviewCpuFallbackRequest, PreviewCpuFallbackResult,
    PreviewCpuFallbackSubmission, PreviewCpuFallbackTask, PreviewCpuOutputTarget,
};
use crate::app::preview_decode_residency::{
    PreviewDecodeResidencyCoordinator, PreviewDecodeResidencyFamily,
};
use crate::app::preview_display_contract::preview_blockers_from_snapshot;
#[cfg(test)]
use crate::app::preview_execution::PreviewDecodeExecutionSummary;
use crate::app::preview_execution::PreviewPlaybackIntent;
use crate::app::preview_execution::{
    PreviewCandidateDecision, PreviewExecutionCoordinator, PreviewGenerationBinding,
    PreviewPreparedPromotion, PreviewSemanticIdentityBuilder,
};
use crate::app::preview_execution::{
    PreviewGpuFrame, PreviewGpuFrameState, PreviewGpuHeterogeneousCompletionError,
    PreviewGpuHeterogeneousExecution, PreviewGpuWorkingInput, PreviewOutputKey,
};
use crate::app::preview_frame_store::PreviewFrameStoreAdapter;
#[cfg(test)]
use crate::app::preview_frame_store::PreviewFrameStoreAdapterConfig;
use crate::app::preview_frame_store::ScopedPreviewRasterFrame;
use crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker;
use crate::app::preview_hardware_admission::PreviewHardwareDecodeAdmissionState;
use crate::app::preview_media_frame::MediaPreviewFrame;
#[cfg(test)]
use crate::app::preview_media_frame::{
    project_preview_media_transform, MediaPreviewGpuSourceFrame, MediaPreviewNativeSourceFrame,
};
use crate::app::preview_media_source::resolve_preview_input_color_space;
#[cfg(test)]
use crate::app::preview_media_task::{
    media_preview_canceled_result, MediaPreviewCancellationPhase, MediaPreviewQueueDisposition,
};
use crate::app::preview_media_task::{
    media_preview_worker, LogicalCancellationObserved, MediaPreviewResult, PreviewShutdownSignal,
};
#[cfg(test)]
use crate::app::preview_quality::normalize_preview_resolution_scale;
use crate::app::preview_quality::{preview_execution_resolution, PreviewRasterRequirement};
use crate::app::preview_raster_frame::{
    preview_raster_presentation_contract, preview_raster_resource_key, PreviewRasterFrame,
};
use crate::app::preview_scheduler_policy::{
    media_preview_forward_prefetch_window_frames, media_preview_residency_reservation,
    media_preview_steady_prefetch_reservation_limit, playback_frame_delivery_kind,
    playback_hardware_recovery_signals, MediaPreviewFailureReason,
    MediaPreviewResidencyReservation, PlaybackDecodeExecution, PlaybackPressureState,
    PlaybackPressureTransition, PreviewScrubAdaptationState,
    MEDIA_PREVIEW_FORWARD_PREFETCH_HORIZON_US, MEDIA_PREVIEW_FORWARD_PREFETCH_MAX_FRAMES,
    MEDIA_PREVIEW_FORWARD_PREFETCH_MIN_FRAMES, MEDIA_PREVIEW_STEADY_PREFETCH_RESERVATION_LIMIT,
};
#[cfg(test)]
use crate::app::preview_scheduler_policy::{
    preview_decode_presentation_quality, MEDIA_PREVIEW_PLAYBACK_PRESSURE_LATE_STREAK_THRESHOLD,
    PREVIEW_SCRUB_SLOW_LATENCY_US,
};
use crate::app::preview_title_task::PreviewTitleTask;
use crate::app::preview_unavailability::{
    PreviewOutputStage, PreviewUnavailability, PreviewUnavailabilityEvidence,
};
#[cfg(test)]
use crate::app::preview_viewer_plan::gpu_composite_layers_for_resolved;
#[cfg(test)]
use crate::app::preview_viewer_plan::viewer_preview_cache_key_for_resolved_plan;
use crate::app::preview_viewer_plan::{
    gpu_layer_for_cached_working, prepare_gpu_composite_layers_with_heterogeneous_effects,
    resolved_preview_decode_execution, resolved_preview_media_residency,
    resolved_preview_presentation_quality, PreparedPreviewViewerGpuLayers,
    PreviewViewerGpuLayerPreparationError, ResolvedPreviewElement, ViewerSampling,
};
use crate::app::preview_visual_dependencies::PreviewVisualDependencyObserver;
use crate::app::preview_visual_execution_task::{
    VisualExecutionAdmission, VisualExecutionFailed, VisualExecutionGpuFailure,
    VisualExecutionPrefixReady, VisualExecutionTask, VisualExecutionTaskConfig,
    VisualExecutionTaskFailure, VisualExecutionTaskKey, VisualExecutionTaskPayload,
    VisualExecutionTaskPoll, VisualExecutionTaskResult,
};
use crate::app::preview_work_notification::{
    preview_work_notification_channel, PreviewWorkNotifier, PreviewWorkWatch,
};
use crate::app::proxy_generation::ProxyGenerationRequestOutcome;
use mondrian_assets::AssetKind;
use mondrian_core::display_contract::{
    DisplayOutputIdentity, DisplayOutputSnapshot, MonitorProfileStatus,
};
#[cfg(test)]
use mondrian_core::timeline_data::AlphaInterpretation;
use mondrian_core::timeline_data::AssetMediaInterpretation;
use mondrian_core::types::{AssetId, ColorSpace, SequenceId};
#[cfg(test)]
use mondrian_core::types::{BlendMode, ColorEngine, Rational};
use mondrian_core::{Resolution, WorkingColorSpace};
use mondrian_editor_state::AuthoringSessionId;
use mondrian_effects::EffectExecutionSessionConfig;
use mondrian_media::{
    preview_decode_cpu_budget, DecodedFrameResidency, DecodedVideoSurfaceFormat, HwAccelBackend,
    HwAccelDeviceSelector, PreviewDecodeAccessMode, PreviewDecodeAdaptiveHints,
    PreviewDecodeCpuBudget, PreviewDecodeDiagnostics, PreviewDecodeExecutionObserver,
    PreviewDecodePath, PreviewDecodeSeekStrategy, PreviewDecodeSessionDisposition,
    PreviewDecodeStageDurations, PreviewDecodeThreadingKind, PreviewHardwareDecodeBlocker,
    PreviewHardwareDecodeCpuTransferStatus, PreviewHardwareDecodeDecision,
    PreviewHardwareDecodeRequest, PreviewScrubAdaptiveClass, PreviewSeekIndexSource,
    VideoColorDiagnosticIssueSummary,
};
#[cfg(test)]
use mondrian_media::{
    DecodedGpuFrameHandleKind, DecodedVideoChromaLocation, DecodedVideoRange,
    DecodedVideoRangeContract, DecodedVideoSampling, MediaFileFingerprint,
    PreviewDecodeExecutionPath, PreviewNativeDecodedFrame, PreviewNativeDecodedFrameHandle,
    PreviewTemporalExtentSource, VideoColorDiagnostic,
};
#[cfg(test)]
use mondrian_renderer::{
    color::{ProgramOutputBoundary, ProgramOutputModule, SourceColorModule},
    evaluate_prepared_visual_program, CpuEncodedColorFrame, CpuSourceColorFrame,
    GpuNativeDecodedFrameImportSource, GpuNativeDecodedFrameTextureFormat, LinearFloatSource,
    PreparedVisualProgram, RenderCpuColorExecutionSession, RenderInputTransform,
    TimelineAdjustmentLayer, TimelineCompositeColorPath, TimelineCompositeElement,
    TimelineCompositeOptions, TimelineEffectColorRuntime, TimelineEvaluationRequest,
    TimelineMediaLayer, TimelineRenderPlanElement, TimelineSolidColorLayer,
    ViewerGpuExecutionLayer,
};
use mondrian_renderer::{
    color::{RenderColorStageDiagnostics, RenderColorStageGpuBlockerBreakdown},
    color_report_vocab, GpuCompositingBlockerReason, GpuCompositingDiagnostics,
    PreparedVisualProgramCacheDiagnostics, RenderColorTransformDiagnostics,
    RenderColorTransformDirection, RenderMonitorAdaptation, TimelineCompositeColorPathSummary,
    TimelineCompositeDiagnostics, TimelineCompositeDomainBlockerBreakdown,
    TimelineCompositeLegacyBreakdown, TimelineCompositeScratch, ViewerHeterogeneousGpuInput,
};
#[cfg(test)]
use mondrian_timeline::sequence::ResolvedInputColor;
use mondrian_timeline::sequence::{
    InputColorResolution, InputColorResolutionSource, InputColorResolutionSourceCounts,
    MissingColorMetadataPolicy, ProgramColorContext, Sequence,
};
/// Default ticketless Window CPU staging horizon, in playback frames.
pub(crate) const WINDOW_CPU_LOOKAHEAD: usize = 4;
const MEDIA_PREVIEW_PLAYBACK_BUFFERING_STALL_TIMEOUT_US: u64 = 250_000;
const MEDIA_PREVIEW_MAX_COMPLETED_RESULTS_PER_POLL: usize = 8;
// Keep decoded payload ownership bounded independently of foreground polling.
// At most one additional result may be held by each of the two decode workers
// while this queue is full; native decoder pool headroom accounts for both.
const MEDIA_PREVIEW_COMPLETED_RESULT_QUEUE_CAPACITY: usize =
    MEDIA_PREVIEW_MAX_COMPLETED_RESULTS_PER_POLL;
const MEDIA_PREVIEW_COMPLETED_RESULTS_POLL_BUDGET_US: u64 = 2_000;

#[cfg(test)]
/// Return the exact production stall threshold to deterministic integration tests.
pub(crate) const fn playback_buffering_stall_timeout_for_test() -> Duration {
    Duration::from_micros(MEDIA_PREVIEW_PLAYBACK_BUFFERING_STALL_TIMEOUT_US)
}

/// UI-independent content made usable by Preview production execution.
#[derive(Debug, Clone)]
pub(crate) enum PreviewPresentationContent<O> {
    /// GPU output published by the active presentation Adapter.
    Gpu(O),
    /// Validated final CPU raster owned by the App preview contract.
    Raster(PreviewRasterFrame),
}

/// Exact presentable value bound to the Frame Demand sampled during evaluation.
///
/// The ticket travels with the value so a later Window or Headless Adapter
/// cannot attach an older candidate to whichever demand happens to be current
/// when UI feedback is synchronized.
#[derive(Debug, Clone)]
pub(crate) struct PreviewPresentationCandidate<T> {
    value: T,
    presentation_ticket: Option<mondrian_playback::FramePresentationTicket>,
    already_visible: bool,
}

impl<T> PreviewPresentationCandidate<T> {
    pub(crate) fn new(
        value: T,
        presentation_ticket: Option<mondrian_playback::FramePresentationTicket>,
    ) -> Self {
        Self { value, presentation_ticket, already_visible: false }
    }

    /// Bind a candidate whose exact physical artifact was already visible
    /// before the current transport coordinate became active.
    pub(crate) fn already_visible(
        value: T,
        presentation_ticket: Option<mondrian_playback::FramePresentationTicket>,
    ) -> Self {
        Self { value, presentation_ticket, already_visible: true }
    }

    /// Exact terminal authority captured with this candidate.
    pub(crate) const fn presentation_ticket(
        &self,
    ) -> Option<mondrian_playback::FramePresentationTicket> {
        self.presentation_ticket
    }

    /// Whether publication only needs to synchronize semantic ownership.
    pub(crate) const fn was_already_visible(&self) -> bool {
        self.already_visible
    }

    /// Consume the candidate after presentation arbitration.
    pub(crate) fn into_value(self) -> T {
        self.value
    }
}

/// UI-independent terminal state of one Preview presentation request.
#[derive(Debug, Clone)]
pub(crate) enum PreviewPresentationState<O> {
    /// Exact current output is usable after its bound ticket is accepted.
    Ready(PreviewPresentationCandidate<PreviewPresentationContent<O>>),
    /// Exact current output is the semantic transparent canvas after its bound
    /// ticket is accepted.
    Transparent(PreviewPresentationCandidate<()>),
    /// Required production work remains pending.
    Loading,
    /// Same-scope prior output is explicitly reusable while work is pending.
    Stale(PreviewPresentationContent<O>),
    /// Current intent cannot produce a valid output.
    Unavailable(PreviewUnavailability),
}

/// Publication decision after the exact heterogeneous Viewer submission
/// reached real GPU completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewVisualGpuCompletionDisposition {
    /// The completion is current, on time, and may become visible.
    PublishCurrent,
    /// The ticketless immediate successor completed on time and may occupy the
    /// bounded prepared-output slot without becoming visible.
    PrepareSuccessor,
    /// The artifact is cache-only, stale, or no longer belongs to this
    /// Preview lifecycle. Adapter resources must be released without
    /// publication.
    Release,
    /// Playback's exact current demand has a terminal outcome whose completion
    /// timestamp must be bound by the App consumption seam.
    TerminalCandidate(mondrian_playback::FrameDeliveryCandidate),
}

pub use super::preview_work_notification::{
    PreviewCallbackShutdownRejection, PreviewWorkCallbackEvidence,
};
pub use super::preview_worker_lifecycle::PreviewOwnedWorkerShutdown;

pub use super::preview_shutdown_evidence::PreviewRuntimeShutdownEvidence;
#[cfg(any(test, feature = "validation"))]
pub use super::preview_shutdown_evidence::{
    PreviewStartupInventory, PreviewStartupOwnerState, PreviewStartupShutdownEvidence,
    PreviewStartupWorkerShutdown,
};

/// Production Preview composition root shared by Window and Headless Adapters.
///
/// `O` is the concrete usable GPU output published by the active presentation
/// Adapter. The runtime treats it as an opaque payload and owns only its exact
/// resolved-output lifetime.
pub struct PreviewProductionRuntime<O: Clone> {
    /// One consumer raster contract shared by current, speculative, and preroll work.
    raster_requirement: Cell<PreviewRasterRequirement>,
    work_notifier: PreviewWorkNotifier,
    work_watch: PreviewWorkWatch,
    jobs: MediaPreviewJobQueueSender,
    results: RefCell<mpsc::Receiver<MediaPreviewResult>>,
    workers: RefCell<Vec<JoinHandle<()>>>,
    unverified_async_worker_reaps: Cell<u32>,
    shutdown: Arc<PreviewShutdownSignal>,
    decode_residency: Arc<PreviewDecodeResidencyCoordinator>,
    observed_decode_residency_retry_revision: Cell<u64>,
    /// Exact access family whose current candidate was denied by the decoder
    /// residency retirement barrier.
    decode_residency_waiting: Cell<Option<PreviewDecodeAccessMode>>,
    decode_worker_resources: mondrian_media::PreviewDecodeWorkerResources,
    frame_store: RefCell<PreviewFrameStoreAdapter>,
    /// One current Viewer candidate is waiting for aggregate media capacity.
    ///
    /// The bit is consumed only after a worker result releases physical work
    /// ownership, and is cleared at every transport-generation boundary.
    media_aggregate_capacity_waiting: Cell<bool>,
    /// Exact current media bindings that reused already-owned Broker work.
    ///
    /// Entries remain until their queued/in-flight owner settles. The next
    /// work poll then publishes one retry edge for the whole Viewer candidate.
    media_existing_work_waiters: RefCell<HashMap<MediaPreviewKey, MediaPreviewExistingWorkBinding>>,
    /// Exact current media keys deferred behind realtime execution pressure.
    ///
    /// Each entry names the Preview generation that observed a live Broker
    /// owner. Once the realtime owner set becomes empty, the retained Timeline
    /// dependency is invalidated and one candidate retry becomes actionable.
    media_execution_pressure_waiters: RefCell<HashMap<MediaPreviewKey, u64>>,
    /// Retry request retained until a consumer actually enters candidate evaluation.
    media_retry_pending: Cell<bool>,
    media_retry_waiter_registrations: Cell<u64>,
    media_retry_acknowledgements: Cell<u64>,
    scrub_adaptation: RefCell<PreviewScrubAdaptationState>,
    execution:
        RefCell<PreviewExecutionCoordinator<ViewerPreviewGenerationKey, ViewerPreviewCacheKey, O>>,
    transport_playing: Cell<bool>,
    transport_epoch: Cell<Option<mondrian_playback::PlaybackEpoch>>,
    playback_pressure: Cell<PlaybackPressureState>,
    #[cfg(any(test, feature = "validation"))]
    last_video_preroll_observation: Cell<Option<PreviewVideoPreroll>>,
    /// Last immutable product resource policy applied at Preview's domain seam.
    ///
    /// Candidate polling is level-triggered, but policy reconfiguration is not:
    /// reapplying an equal decision would repeatedly take cache/decoder locks on
    /// the realtime presentation thread without changing any authority.
    applied_resource_decision:
        Cell<Option<crate::app::execution_resource_coordination::PreviewExecutionDecision>>,
    applied_resource_trim: Cell<crate::app::execution_resource_coordination::ResourceTrimRequest>,
    effect_frontier_device: RefCell<Option<mondrian_renderer::NativeEffectFrontier>>,
    heterogeneous_effect_decision: Cell<
        crate::app::execution_resource_coordination::PreviewHeterogeneousEffectExecutionDecision,
    >,
    scheduler: MediaPreviewScheduler,
    title_task: RefCell<PreviewTitleTask>,
    visual_execution: Option<VisualExecutionTask>,
    viewer_edit_confirmation: Cell<Option<super::preview_viewer_overlay::ViewerEditConfirmation>>,
    visual_execution_start_failure: Option<String>,
    visual_execution_health_failed: Cell<bool>,
    cpu_fallback_task: Option<PreviewCpuFallbackTask>,
    cpu_fallback_start_failure: Option<String>,
    viewer_cpu_fallback_active: Cell<bool>,
    viewer_signal_monitoring: Cell<(
        mondrian_core::ProgramScopesTap,
        mondrian_core::SignalMonitoringSettings,
    )>,
    cpu_playback_cost: Cell<Option<request_scheduler::CpuPlaybackCost>>,
    cpu_fallback_in_flight:
        RefCell<Option<super::preview_cpu_fallback_task::PreviewCpuFallbackPending>>,
    cpu_fallback_failure: RefCell<Option<(PreviewOutputKey, VisualExecutionFailureView)>>,
    timeline_render_cache: RefCell<crate::app::preview_render_cache::PreviewTimelineRenderCache>,
    visual_ready: RefCell<HashMap<VisualExecutionTaskKey, VisualExecutionPrefixReady>>,
    visual_failures: RefCell<HashMap<VisualExecutionTaskKey, VisualExecutionFailureView>>,
    native_visual_gui_registry:
        RefCell<Option<Arc<super::preview_native_gui::PreviewNativeGuiRegistry>>>,
    native_visual_gui_revision: Cell<Option<u64>>,
    pending_native_visual_gui_refresh: Cell<Option<u64>>,
    editor_refresh_scale: Cell<Option<EditorRefreshScale>>,
    pending_native_visual_question:
        RefCell<Option<super::preview_native_gui::NativeVisualQuestionPresentation>>,
    pending_native_visual_actions: RefCell<super::preview_native_gui::NativeVisualGuiActionBatch>,
    pending_processor_sources:
        RefCell<Vec<super::preview_processor_sources::PreviewProcessorSourceRequest>>,
    current_processor_feedback_scope:
        Cell<Option<super::preview_processor_feedback::PreviewProcessorFeedbackScope>>,
    // Candidate selection can drain a prefix completion before the App poll.
    pending_visual_progress_end:
        Cell<Option<super::preview_processor_feedback::PreviewProcessorFeedbackScope>>,
    pending_processor_feedback:
        RefCell<Option<super::preview_processor_feedback::PreviewProcessorFeedbackUpdate>>,
    // One accepted preparation completion can precede a different current
    // composition scope. Keep its actual receipts until the same Viewer poll.
    completed_preparation_feedback:
        RefCell<Option<Box<super::preview_processor_feedback::PreviewProcessorFeedbackUpdate>>>,
    media_execution_failures: RefCell<HashMap<MediaPreviewKey, (u64, MediaPreviewFailureReason)>>,
    media_worker_start_failure: Option<String>,
    media_worker_health_failed: Cell<bool>,
    last_current_media_admission: Cell<Option<&'static str>>,
    last_gpu_loading_reason: Cell<Option<&'static str>>,
    visual_terminal_candidates: RefCell<Vec<mondrian_playback::FrameDeliveryCandidate>>,
    visual_program_authoring_session: Cell<Option<AuthoringSessionId>>,
    last_committed_relink: Cell<Option<u64>>,
    visual_programs: RefCell<mondrian_renderer::PreparedVisualProgramCache>,
    grain_calibration: RefCell<grain_calibration::PreviewGrainCalibrationCache>,
    title_assets: RefCell<title_assets::PreviewTitleAssets>,
    future_media_window: RefCell<request_scheduler::FutureMediaWindowCache>,
    still_affinity: RefCell<request_scheduler::StillDemandAffinity>,
    visual_dependencies: PreviewVisualDependencyObserver,
    visual_dependency_health_failed: Cell<bool>,
    scratch: RefCell<TimelineCompositeScratch>,
    evaluation_working_set: RefCell<EvaluationWorkingSet>,
    evaluation_working_set_clock: Cell<u64>,
    current_auxiliary_advisory: RefCell<Option<timeline_evaluation::CurrentAuxiliaryAdvisory>>,
    last_color_rejection: RefCell<Option<PreviewColorRejection>>,
    unavailability_evidence: RefCell<PreviewUnavailabilityEvidence>,
    display_snapshot: RefCell<Option<DisplayOutputSnapshot>>,
    display_snapshot_identity: Cell<Option<DisplayOutputIdentity>>,
    /// Latest exact CPU Viewer output prepared for a user-triggered Gallery capture.
    last_gallery_capture: RefCell<Option<crate::app::product_action::GalleryCaptureStillPayload>>,
    hardware_decode_admission: Cell<PreviewHardwareDecodeAdmissionState>,
    decode_cpu_budget: PreviewDecodeCpuBudget,
    decode_worker_count: usize,
    decode_execution_watch: PreviewDecodeWorkerExecutionWatch,
    metrics: PreviewMetrics,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewWorkerIsolation {
    RequiredPackaged,
    #[cfg(test)]
    DirectTestAdapter,
}

impl PreviewWorkerIsolation {
    const fn requires_packaged_worker(self) -> bool {
        matches!(self, Self::RequiredPackaged)
    }
}

#[derive(Clone, Copy)]
struct EditorRefreshScale {
    scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
    scale: mondrian_playback::PreviewResolutionScale,
    question_observed: bool,
}

/// Physical carrier whose production Adapter owns this presentation attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewPresentationCarrier {
    /// A CPU-only consumer explicitly requests the canonical raster boundary.
    CpuRaster,
    /// The Window GPU owner must publish its exact external texture first.
    ExternalGpu,
}

impl<O: Clone> PreviewProductionRuntime<O> {
    /// A Root section-backed projection. This cannot manufacture native owners,
    /// current author snapshots or a GUI claim from an author display address.
    /// Returns whether this change retired the paused picture generation.
    pub(crate) fn set_native_visual_gui_registry(
        &self,
        registry: Arc<super::preview_native_gui::PreviewNativeGuiRegistry>,
        active_panel: bool,
    ) -> bool {
        registry.set_panel_active(active_panel);
        let revision = registry.revision();
        let changed_owner = self
            .native_visual_gui_registry
            .borrow()
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, &registry));
        let previous_revision = self.native_visual_gui_revision.replace(Some(revision));
        let changed = changed_owner || previous_revision != Some(revision);
        *self.native_visual_gui_registry.borrow_mut() = Some(registry);
        if changed && let Some(task) = &self.visual_execution {
            task.reconcile_native_guis();
        }
        let replaced_still_generation = changed && !self.transport_playing.get();
        if replaced_still_generation {
            self.invalidate_preview_generation();
            self.pending_native_visual_gui_refresh.set(active_panel.then_some(revision));
            self.work_notifier.retry_became_actionable();
        }
        replaced_still_generation
    }

    fn native_visual_gui_work(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        sequence: mondrian_core::SequenceId,
        scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
    ) -> Option<super::preview_native_gui::PreviewNativeGuiWorkBatch> {
        use super::preview_native_gui::{
            NativeVisualGuiPlanningIdentity, NativeVisualGuiWorkPurpose,
        };
        let registry = self.native_visual_gui_registry.borrow();
        let registry = registry.as_ref()?;
        let authoring = snapshot.authoring()?;
        let transport = snapshot.transport();
        if transport.is_speculative_preparation() {
            return None;
        }
        let purpose = if transport.is_playing()
            || transport.seek_source() != super::ui_actions::TimelineSeekSource::Settled
        {
            NativeVisualGuiWorkPurpose::Observe
        } else if self.pending_native_visual_gui_refresh.get() == Some(registry.revision()) {
            NativeVisualGuiWorkPurpose::EditorRefresh
        } else {
            NativeVisualGuiWorkPurpose::StillPoll
        };
        registry.bind_work(
            NativeVisualGuiPlanningIdentity {
                session: authoring.session_id(),
                author_generation: authoring.author_generation(),
                sequence,
            },
            scope,
            purpose,
        )
    }

    fn observe_native_visual_question(
        &self,
        presentation: super::preview_native_gui::NativeVisualQuestionPresentation,
        generation: u64,
        epoch: Option<mondrian_playback::PlaybackEpoch>,
    ) {
        let scope = presentation.scope();
        if self.current_processor_feedback_scope.get() != Some(scope)
            || scope.generation != generation
            || epoch != Some(scope.epoch)
            || !presentation.is_current()
        {
            presentation.dismiss();
            return;
        }
        let mut pending = self.pending_native_visual_question.borrow_mut();
        if pending.as_ref().is_some_and(|current| current.is_current()) {
            presentation.dismiss();
        } else {
            if let Some(mut refresh) = self.editor_refresh_scale.get()
                && refresh.scope == scope
            {
                refresh.question_observed = true;
                self.editor_refresh_scale.set(Some(refresh));
            }
            *pending = Some(presentation);
        }
    }

    pub(crate) fn take_native_visual_question(
        &self,
    ) -> Option<super::preview_native_gui::NativeVisualQuestionPresentation> {
        let presentation = self.pending_native_visual_question.borrow_mut().take()?;
        if self.current_processor_feedback_scope.get() == Some(presentation.scope())
            && presentation.is_current()
        {
            Some(presentation)
        } else {
            presentation.dismiss();
            None
        }
    }
    /// Enter bounded CPU Viewer execution after a concrete Window GPU failure.
    /// The active semantic generation is retained; only the execution Adapter
    /// changes. Native decode admission is bypassed by media requests while
    /// this mode is active so the fallback worker always receives CPU pixels.
    pub(crate) fn request_viewer_cpu_fallback(&self, reason: impl Into<String>) {
        let reason = reason.into();
        if !self.viewer_cpu_fallback_active.replace(true) {
            self.cpu_playback_cost.set(None);
            tracing::warn!(%reason, "Window Viewer enabled bounded CPU fallback execution");
        } else {
            tracing::debug!(%reason, "Window Viewer CPU fallback remains active");
        }
        self.cpu_fallback_failure.borrow_mut().take();
        self.invalidate_preview_generation();
        self.clear_decoder_resource_preview_residency();
        self.execution.borrow_mut().clear_output();
        self.work_notifier.retry_became_actionable();
    }

    /// Leave CPU fallback after the Window rebuilt a healthy GPU generation.
    pub(crate) fn clear_viewer_cpu_fallback(&self) {
        if self.viewer_cpu_fallback_active.replace(false) {
            self.cpu_playback_cost.set(None);
            self.retire_cpu_fallback_pending();
            self.cpu_fallback_failure.borrow_mut().take();
            self.invalidate_preview_generation();
            self.work_notifier.retry_became_actionable();
        }
    }

    pub(crate) fn set_viewer_signal_monitoring(
        &self,
        tap: mondrian_core::ProgramScopesTap,
        settings: mondrian_core::SignalMonitoringSettings,
    ) -> bool {
        let next = (tap, settings);
        if self.viewer_signal_monitoring.get() == next {
            return false;
        }
        self.viewer_signal_monitoring.set(next);
        self.invalidate_preview_generation();
        self.execution.borrow_mut().clear_output();
        self.work_notifier.retry_became_actionable();
        true
    }

    fn retire_cpu_fallback_pending(&self) {
        self.stop_cpu_fallback_pending(None);
    }

    fn stop_cpu_fallback_pending(
        &self,
        replacement: Option<&super::preview_cpu_fallback_task::PreviewCpuFallbackAttempt>,
    ) {
        let Some(pending) = self.cpu_fallback_in_flight.borrow_mut().take() else {
            return;
        };
        let old = &pending.attempt;
        if replacement.is_some_and(|next| {
            old.generation == next.generation
                && old.epoch == next.epoch
                && old.target == next.target
                && old.intent.quality_revision == next.intent.quality_revision
                && old.intent.frame != next.intent.frame
                && old.semantic_key.sequence_id == next.semantic_key.sequence_id
                && (old.semantic_key.width, old.semantic_key.height)
                    == (next.semantic_key.width, next.semantic_key.height)
        }) {
            pending.cancellation.replace_frame();
        } else {
            pending.cancellation.cancel();
        }
        if pending.completion.is_some() && !pending.attempt.reusable {
            self.frame_store.borrow_mut().forget_viewer_frame(&pending.attempt.output_key);
        }
    }

    pub(crate) fn set_raster_requirement(&self, requirement: PreviewRasterRequirement) -> bool {
        if self.raster_requirement.replace(requirement) == requirement {
            return false;
        }
        self.invalidate_preview_generation();
        self.future_media_window.borrow_mut().clear_lowering_plans();
        self.work_notifier.retry_became_actionable();
        true
    }

    // A still admitted for a native Inspector refresh can be waiting for a
    // human. Pressure must not replace the invocation or displace its reply
    // before the main thread can consume it. Only the raster scale is held.
    // Cache trims, execution grants and cancellation remain live.
    fn execution_scale(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> mondrian_playback::PreviewResolutionScale {
        let transport = snapshot.transport();
        let requirement = self.raster_requirement.get();
        if let Some(refresh) = self.editor_refresh_scale.get()
            && !transport.is_playing()
            && !transport.is_speculative_preparation()
            && transport.seek_source() == super::ui_actions::TimelineSeekSource::Settled
            && transport.epoch() == refresh.scope.epoch
            && self.current_processor_feedback_scope.get() == Some(refresh.scope)
            && let Some(author) = snapshot.authoring()
            && let Some(sequence) = author.active_sequence()
            && self.execution.borrow().current_generation_key().is_some_and(|current| {
                current.still_frame == Some(transport.current_frame().max(0))
                    && current.sequence_id == sequence.id
                    && current.sequence_revision == sequence.revision
                    && current.project_author_generation == author.author_generation()
                    && current.raster_requirement == requirement
            })
        {
            return refresh.scale;
        }
        requirement.execution_scale(transport.runtime_scale())
    }

    fn execution_dimensions(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        sequence: &Sequence,
    ) -> (u32, u32) {
        let resolution = self.raster_requirement.get().execution_resolution(
            sequence.settings.resolution,
            sequence.settings.preview.resolution_scale,
            self.execution_scale(snapshot),
        );
        (resolution.width, resolution.height)
    }

    fn admit_editor_refresh(
        &self,
        scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) {
        if self.editor_refresh_scale.get().is_some_and(|entry| entry.scope == scope) {
            return;
        }
        self.editor_refresh_scale.set(Some(EditorRefreshScale {
            scope,
            scale: self.execution_scale(snapshot),
            question_observed: false,
        }));
    }

    // A successful question belongs to this exact paused view. Re-rendering
    // the same picture at another scale would open a new invocation without
    // the original service. A different view, work key or transport retires
    // the binding through the normal feedback lifecycle.
    fn complete_editor_refresh(
        &self,
        scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
    ) {
        if !self.editor_refresh_scale.get().is_some_and(|entry| entry.question_observed) {
            self.finish_editor_refresh(scope);
        }
    }

    fn finish_editor_refresh(
        &self,
        scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
    ) {
        if self.editor_refresh_scale.get().is_some_and(|entry| entry.scope == scope) {
            self.editor_refresh_scale.set(None);
        }
    }

    fn viewer_cpu_fallback_display_unavailability(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> Option<PreviewUnavailability> {
        if snapshot.viewer_display() == &mondrian_core::DisplayManagementPolicy::default() {
            return None;
        }
        let blocker = PreviewGpuOutputBlocker::UnsupportedFeature {
            feature: "cpu_viewer_display_policy_carrier".to_owned(),
            reason: "bounded CPU Viewer fallback uses the fixed sRGB UI atlas and cannot execute a non-default monitor/HDR/ICC policy".to_owned(),
        };
        self.record_preview_gpu_output_blocker(&blocker);
        Some(PreviewUnavailability::blocked(
            PreviewOutputStage::DisplayContract,
            blocker.description(),
        ))
    }

    fn schedule_cpu_fallback(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        resolved: &ResolvedPlanView,
        width: u32,
        height: u32,
        preserve_current_output: bool,
        target: super::preview_cpu_fallback_task::PreviewCpuOutputTarget,
    ) -> PreviewGpuFrameState {
        use super::preview_cpu_fallback_task::{
            PreviewCpuFallbackAttempt, PreviewCpuFallbackPending,
        };
        let semantic_key = match target {
            PreviewCpuOutputTarget::Raster => &resolved.cpu_cache_key,
            PreviewCpuOutputTarget::WorkingGpu => &resolved.cache_key,
        };
        let generation = self.execution.borrow().generation();
        let epoch = snapshot.transport().epoch();
        let intent = snapshot.transport().playback_intent();
        if self.cpu_fallback_in_flight.borrow().as_ref().is_some_and(|pending| {
            pending.attempt.generation == generation
                && pending.attempt.epoch == epoch
                && pending.attempt.semantic_key == *semantic_key
                && pending.attempt.intent == intent
                && pending.attempt.target == target
        }) {
            return PreviewGpuFrameState::Loading;
        }
        let ready = match target {
            PreviewCpuOutputTarget::Raster => {
                resolved.cache_reusable
                    && self.frame_store.borrow_mut().viewer_frame(semantic_key).is_some()
            }
            PreviewCpuOutputTarget::WorkingGpu => {
                resolved.cache_reusable
                    && self.frame_store.borrow_mut().viewer_working_frame(semantic_key).is_some()
            }
        };
        if ready {
            // Working pixels still need GPU execution. Only the exact next
            // display raster can discharge preroll without an Adapter lease.
            return if target == PreviewCpuOutputTarget::Raster
                && snapshot.transport().is_successor_preparation()
            {
                PreviewGpuFrameState::PreparedRaster(intent)
            } else if preserve_current_output {
                PreviewGpuFrameState::Prepared
            } else {
                PreviewGpuFrameState::Loading
            };
        }
        self.cpu_fallback_failure
            .borrow_mut()
            .take_if(|(_, reason)| reason.retry_is_ready());
        if let Some((_, reason)) = self
            .cpu_fallback_failure
            .borrow()
            .as_ref()
            .filter(|(key, _)| key == semantic_key)
        {
            return self.unavailable_gpu_candidate_with_retention(
                reason.unavailability(PreviewOutputStage::GpuComposite),
                preserve_current_output,
            );
        }
        // Polls on either side of a clock tick can otherwise start a native
        // render just before a different current frame takes the CPU slot.
        if snapshot.transport().should_defer_successor_cpu_work() {
            return PreviewGpuFrameState::Loading;
        }
        let source_policy = self.media_source_work_policy(snapshot);
        let speculative = snapshot.transport().is_speculative_preparation();
        // A new job would fail its first worker checkpoint, but admission
        // would already have displaced the owner of a different picture.
        // Keep ready hits and matching jobs above authoritative.
        if source_policy.demand_identity.is_some()
            && self.report_expired_cpu_demand(snapshot.transport(), Instant::now())
        {
            return PreviewGpuFrameState::Loading;
        }
        // A ready current picture, a matching owner and terminal demand
        // handling above always win. Only defer a new competing CPU job.
        if self.paces_cpu_output(target, resolved.cache_reusable)
            && !resolved.approximation.is_interactive()
            && self.defer_window_cpu_start(snapshot, semantic_key)
        {
            return PreviewGpuFrameState::Loading;
        }
        if speculative && source_policy.deadline.is_some_and(|deadline| Instant::now() >= deadline)
        {
            // Ticketless CPU work has no current-frame delivery to carry a
            // late result. Report the original work horizon before retrying.
            return self.unavailable_gpu_candidate_with_retention(
                PreviewUnavailability::stopped(
                    PreviewOutputStage::TimelineComposite,
                    "CPU fallback missed its original preparation deadline",
                ),
                preserve_current_output,
            );
        }
        if speculative
            && self.cpu_fallback_in_flight.borrow().as_ref().is_some_and(|pending| {
                pending.attempt.generation == generation
                    && pending.attempt.epoch == epoch
                    && (!pending.attempt.speculative || pending.completion.is_none())
            })
        {
            // Queue space does not release active work's source replies or a
            // current frame's completion. Only a current demand may interrupt
            // an unrelated speculative attempt.
            return PreviewGpuFrameState::Loading;
        }
        let Some(task) = self.cpu_fallback_task.as_ref() else {
            return self.unavailable_gpu_candidate_with_retention(
                PreviewUnavailability::failed(
                    PreviewOutputStage::GpuComposite,
                    self.cpu_fallback_start_failure
                        .as_deref()
                        .unwrap_or("Preview CPU fallback worker is unavailable"),
                ),
                preserve_current_output,
            );
        };
        let cached_working =
            resolved.working.as_ref().map(|owned| (**owned).clone()).or_else(|| {
                resolved
                    .cache_reusable
                    .then(|| {
                        resolved.render_cache_identity.and_then(|identity| {
                            self.timeline_render_cache.borrow().ready_frame(identity)
                        })
                    })
                    .flatten()
            });
        if let Err(error) = self.scratch.borrow().admit_cpu_active_working_set(
            resolved.cpu_materialization_active_bytes,
            mondrian_renderer::TimelineCpuCompositePrecision::Float32,
        ) {
            return self.unavailable_gpu_candidate_with_retention(
                PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineComposite,
                    error.to_string(),
                ),
                preserve_current_output,
            );
        }
        let working_reservation = if target == PreviewCpuOutputTarget::WorkingGpu {
            let bytes = match &cached_working {
                Some(frame) => {
                    frame.rgba_f32().data.capacity().checked_mul(std::mem::size_of::<[f32; 4]>())
                }
                None => usize::try_from(width)
                    .ok()
                    .and_then(|width| {
                        usize::try_from(height).ok().and_then(|height| width.checked_mul(height))
                    })
                    .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>())),
            };
            let Some(work) =
                bytes.and_then(|bytes| self.frame_store.borrow_mut().reserve_working_result(bytes))
            else {
                return self.unavailable_gpu_candidate_with_retention(
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineComposite,
                        "Viewer working pixels exceed their shared live residency grant",
                    ),
                    preserve_current_output,
                );
            };
            Some(work)
        } else {
            None
        };
        let (output_key, candidate_id) = match target {
            PreviewCpuOutputTarget::Raster if !resolved.cache_reusable => {
                let id = self.execution.borrow_mut().issue_candidate_id();
                (semantic_key.with_execution_nonce(id), Some(id))
            }
            PreviewCpuOutputTarget::Raster => (semantic_key.clone(), None),
            PreviewCpuOutputTarget::WorkingGpu => {
                let id = self.execution.borrow_mut().issue_candidate_id();
                let key = if resolved.cache_reusable {
                    semantic_key.clone()
                } else {
                    semantic_key.with_execution_nonce(id)
                };
                (key, Some(id))
            }
        };
        let auxiliary_work_reservation = if cached_working.is_none() {
            let required = match super::preview_auxiliary::resolved_auxiliary_working_bytes(
                &resolved.elements,
            ) {
                Ok(required) => required,
                Err(error) => {
                    return self.unavailable_gpu_candidate_with_retention(
                        error.unavailability(),
                        preserve_current_output,
                    )
                }
            };
            match super::preview_auxiliary::reserve_auxiliary_working_set(
                &mut self.frame_store.borrow_mut(),
                required,
            ) {
                Ok(reservation) => reservation,
                Err(reason) => {
                    return self
                        .unavailable_gpu_candidate_with_retention(reason, preserve_current_output)
                }
            }
        } else {
            None
        };
        let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
            &output_key,
            generation,
            epoch,
        );
        let attempt = PreviewCpuFallbackAttempt {
            generation,
            epoch,
            semantic_key: semantic_key.clone(),
            output_key: output_key.clone(),
            intent,
            target,
            candidate_id,
            reusable: resolved.cache_reusable,
            speculative,
        };
        // Retiring the tracked slot cancels this attempt without invalidating
        // its replacement, other Preview workers, or the execution generation.
        let cancellation = mondrian_core::ExecutionCancellationToken::new();
        let request = PreviewCpuFallbackRequest {
            start_deadline: snapshot
                .transport()
                .demand()
                .filter(|_| !snapshot.transport().is_priming())
                .and_then(PreviewFrameDemandSnapshot::start_deadline),
            source_work: Some(resolved.processor_source_work(source_policy)),
            native_frame_authoring: (!snapshot.transport().is_speculative_preparation()
                && (target == PreviewCpuOutputTarget::WorkingGpu || !resolved.cache_reusable))
                .then(|| super::preview_execution::NativeFrameAuthoring::from_snapshot(snapshot))
                .flatten(),
            viewer_edit_confirmation: self.viewer_edit_confirmation_for(
                snapshot,
                super::preview_viewer_overlay::ViewerOverlayWorker::CpuFallback,
            ),
            attempt: Some(attempt.clone()),
            working_reservation,
            auxiliary_work_reservation,
            output_target: target,
            interactive_approximation: resolved.approximation.needs_root_cpu(),
            native_gui_work: if resolved.approximation.is_interactive() {
                None
            } else {
                self.native_visual_gui_work(snapshot, resolved.cpu_cache_key.sequence_id, scope)
            },
            cancellation: cancellation.clone(),
            cpu_materialization_active_bytes: resolved.cpu_materialization_active_bytes,
            cpu_working_set_grant: self.scratch.borrow().cpu_working_set_diagnostics().grant,
            effect_session_config: self
                .heterogeneous_effect_decision
                .get()
                .cpu_prefix_grant()
                .effect_session(),
            generation,
            epoch,
            output_key,
            width,
            height,
            elements: Arc::clone(&resolved.elements),
            color_context: resolved.color_context.clone(),
            render_cache_identity: resolved.render_cache_identity,
            sampling: resolved.sampling,
            cached_working,
            monitoring_tap: self.viewer_signal_monitoring.get().0,
            monitoring_settings: self.viewer_signal_monitoring.get().1,
        };
        let refresh = request
            .native_gui_work
            .as_ref()
            .is_some_and(|work| work.carries_editor_refresh());
        match task.submit(request) {
            PreviewCpuFallbackSubmission::Scheduled => {
                if !snapshot.transport().is_speculative_preparation() {
                    self.bind_current_processor_feedback_scope(scope);
                    if refresh {
                        self.admit_editor_refresh(scope, snapshot);
                    }
                }
                if !resolved.approximation.is_interactive() {
                    self.pending_native_visual_gui_refresh.set(None);
                }
                self.stop_cpu_fallback_pending(Some(&attempt));
                self.cpu_fallback_in_flight.borrow_mut().replace(PreviewCpuFallbackPending {
                    deferred_stop: None,
                    attempt,
                    cancellation,
                    completion: None,
                });
                self.execution.borrow_mut().set_pending(true);
                PreviewGpuFrameState::Loading
            }
            PreviewCpuFallbackSubmission::Busy => {
                self.execution.borrow_mut().set_pending(true);
                PreviewGpuFrameState::Loading
            }
            PreviewCpuFallbackSubmission::Disconnected => self
                .unavailable_gpu_candidate_with_retention(
                    PreviewUnavailability::failed(
                        PreviewOutputStage::GpuComposite,
                        "Preview CPU fallback worker disconnected",
                    ),
                    preserve_current_output,
                ),
        }
    }

    /// Create an empty preview service.
    pub fn new() -> Self {
        let decode_cpu_budget = preview_decode_cpu_budget();
        let worker_count = media_preview_worker_count().min(decode_cpu_budget.preview_worker_count);
        Self::with_worker_count(decode_cpu_budget, worker_count)
    }

    #[cfg(test)]
    pub(crate) fn new_without_workers_for_test() -> Self {
        Self::with_worker_count(preview_decode_cpu_budget(), 0)
    }

    #[cfg(test)]
    pub(crate) fn install_timeline_render_cache_for_test(
        &self,
        config: mondrian_render_cache::TimelineRenderCacheConfig,
    ) -> Result<(), std::io::Error> {
        let work_notifier = self.work_notifier.clone();
        let notifier = Arc::new(move || {
            work_notifier.result_became_pollable();
        });
        let service = mondrian_render_cache::TimelineRenderCacheService::start_with_notifier(
            config, notifier,
        )?;
        *self.timeline_render_cache.borrow_mut() =
            crate::app::preview_render_cache::PreviewTimelineRenderCache::with_service(service);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn clear_memory_residency_for_persistent_cache_test(&self) {
        self.clear_all_preview_residency();
        self.execution.borrow_mut().clear_output();
        self.timeline_render_cache.borrow_mut().clear_memory_state_for_test();
    }

    #[cfg(test)]
    /// Create a workerless Runtime with a deterministic media-scheduler clock.
    pub(crate) fn new_without_workers_with_scheduler_clock_for_test<C>(clock: C) -> Self
    where
        C: mondrian_playback::MonotonicRuntimeClock,
    {
        Self::with_worker_count_and_scheduler(
            preview_decode_cpu_budget(),
            0,
            MediaPreviewScheduler::with_clock_for_test(clock),
            PreviewWorkerIsolation::DirectTestAdapter,
        )
    }

    fn with_worker_count(decode_cpu_budget: PreviewDecodeCpuBudget, worker_count: usize) -> Self {
        let scheduler = MediaPreviewScheduler::default();
        Self::with_worker_count_and_scheduler(
            decode_cpu_budget,
            worker_count,
            scheduler,
            PreviewWorkerIsolation::RequiredPackaged,
        )
    }

    #[cfg(test)]
    fn with_direct_worker_count_for_test(
        decode_cpu_budget: PreviewDecodeCpuBudget,
        worker_count: usize,
    ) -> Self {
        Self::with_worker_count_and_scheduler(
            decode_cpu_budget,
            worker_count,
            MediaPreviewScheduler::default(),
            PreviewWorkerIsolation::DirectTestAdapter,
        )
    }

    /// Clone the payload-free completion watch shared by every Preview worker.
    ///
    /// Revisions only indicate that result transports should be polled. The
    /// Runtime's typed result pumps remain the sole completion authority.
    pub(crate) fn work_watch(&self) -> PreviewWorkWatch {
        self.work_watch.clone()
    }

    /// Clone the latest exact CPU Viewer output as a named Gallery capture payload.
    ///
    /// GPU-only presentation intentionally returns `None` until its explicit
    /// readback path publishes equivalent working-linear evidence.
    pub fn gallery_capture_payload(
        &self,
        name: impl Into<String>,
    ) -> Option<crate::app::product_action::GalleryCaptureStillPayload> {
        self.last_gallery_capture.borrow().clone().map(|mut payload| {
            payload.name = name.into();
            payload
        })
    }

    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn last_video_preroll_observation_for_test(&self) -> Option<PreviewVideoPreroll> {
        self.last_video_preroll_observation.get()
    }

    #[cfg(test)]
    pub(crate) fn seed_pending_preview_work_for_test(&self) {
        self.seed_pending_preview_work_with_access_mode_for_test(
            PreviewDecodeAccessMode::ScrubCursor,
            None,
        );
    }

    #[cfg(all(test, feature = "validation"))]
    pub(crate) fn retain_shutdown_worker_for_test(&self, worker: JoinHandle<()>) {
        self.workers.borrow_mut().push(worker);
    }

    #[cfg(test)]
    pub(crate) fn seed_pending_playback_current_preview_work_for_test(
        &self,
        demand_identity: mondrian_playback::FrameDemandIdentity,
    ) -> MediaPreviewKey {
        self.seed_pending_preview_work_with_access_mode_for_test(
            PreviewDecodeAccessMode::PlaybackCursor,
            Some(demand_identity),
        )
    }

    #[cfg(test)]
    fn test_frame_demand_identity() -> mondrian_playback::FrameDemandIdentity {
        let mut engine = mondrian_playback::PlaybackEngine::new(
            Rational::new(1, 25),
            mondrian_playback::PlaybackPolicy::default(),
        )
        .expect("playback engine");
        engine
            .play_timeline(
                mondrian_playback::PlaybackTimelineBinding::new(None, 0, Rational::new(1, 25), 10)
                    .expect("timeline binding"),
                mondrian_core::FramePosition::new(0, Rational::new(1, 25)),
                mondrian_playback::MonotonicTimestamp::ZERO,
            )
            .expect("playback demand");
        engine.frame_demand().expect("frame demand").identity()
    }

    #[cfg(test)]
    fn seed_pending_preview_work_with_access_mode_for_test(
        &self,
        access_mode: PreviewDecodeAccessMode,
        demand_identity: Option<mondrian_playback::FrameDemandIdentity>,
    ) -> MediaPreviewKey {
        let key = MediaPreviewKey::test_cpu(
            PathBuf::from("E:/media/pending-preview.mov"),
            MediaPreviewKey::test_fingerprint(1_920),
            mondrian_core::TimelineTime::ZERO,
            Resolution { width: 1920, height: 1080 },
            mondrian_media::PreviewSourceColorContract::automatic(
                ColorSpace::Srgb,
                DecodedVideoRange::Full,
            ),
        );
        let generation = self.scheduler.begin_generation();
        let _ = self.scheduler.request_with_demand_identity(
            key.clone(),
            generation,
            MediaPreviewRequestPriority::Current,
            access_mode,
            demand_identity,
        );
        let hardware_decode_request = self.hardware_decode_request_for_key(access_mode, &key);
        let _ = self.jobs.enqueue(MediaPreviewJob {
            key: key.clone(),
            generation,
            priority: MediaPreviewRequestPriority::Current,
            access_mode,
            adaptive_hints: PreviewDecodeAdaptiveHints::default(),
            hardware_decode_request,
            hardware_decode_device_selector: self
                .hardware_decode_device_selector_for_access_mode(access_mode),
            enqueued_at: Instant::now(),
            deadline_at: None,
            demand_identity,
            execution_id: None,
            residency_work: None,
        });
        self.execution.borrow_mut().invalidate(|| generation);
        self.execution.borrow_mut().set_pending(true);
        key
    }

    /// Build a CPU working-space preview frame suitable for the app-window GPU output boundary.
    ///
    /// The returned frame is not display encoded. The app window owns wgpu recording,
    /// output texture registration, and texture lifetime.
    pub(crate) fn gpu_preview_frame(
        &self,
        request: PreviewFrameExecutionRequest<'_>,
    ) -> PreviewGpuFrameState {
        let candidate_started = Instant::now();
        let mut observation = PreviewWorkObservation::new(
            request.snapshot().transport().current_frame(),
            "candidate-preamble",
        );
        // Only the ordinary current evaluation acknowledges the shared media
        // retry. Polling and ticketless preparation cannot consume its bounded
        // future-window refill opportunity.
        if !request.snapshot().transport().is_speculative_preparation()
            && self.media_retry_pending.replace(false)
        {
            bump(&self.media_retry_acknowledgements);
        }
        self.last_gpu_loading_reason.set(None);
        let snapshot = request.snapshot();
        let proxy_demands = request.proxy_demands();
        let transport = snapshot.transport();
        let unavailable_gpu_candidate = |reason| {
            self.unavailable_gpu_candidate_with_retention(
                reason,
                transport.is_speculative_preparation(),
            )
        };
        bump(&self.metrics.gpu_preview_candidate_requests);
        self.synchronize_visual_program_authoring_session(snapshot);
        let terminal_promotion = self.promote_terminal_output_before_retirement(snapshot);
        self.synchronize_transport_intent(transport.intent());
        if transport.is_playing()
            && !transport.is_speculative_preparation()
            && let Some(active) = transport.demand().map(PreviewFrameDemandSnapshot::identity)
        {
            self.scheduler.synchronize_playback_current_demand(active);
        }
        self.pump_visual_execution_results(
            transport
                .is_playing()
                .then(|| transport.demand().map(PreviewFrameDemandSnapshot::identity))
                .flatten(),
        );
        let _ = self.pump_processor_source_requests();
        let preamble_us = app_duration_us(candidate_started.elapsed());
        observation.next("candidate-color-contract");
        self.execution.borrow_mut().set_pending(false);
        self.last_color_rejection.replace(None);
        let Some(authoring) = snapshot.authoring() else {
            self.invalidate_preview_generation();
            self.scheduler.prune_obsolete();
            return unavailable_gpu_candidate(PreviewUnavailability::no_content(
                PreviewOutputStage::Project,
                "no active Sequence",
            ));
        };
        let Some(sequence) = authoring.active_sequence() else {
            self.invalidate_preview_generation();
            self.scheduler.prune_obsolete();
            return unavailable_gpu_candidate(PreviewUnavailability::no_content(
                PreviewOutputStage::Project,
                "no active Sequence",
            ));
        };
        if let Err(reason) = self.apply_visual_dependency_refreshes() {
            return unavailable_gpu_candidate(reason);
        }
        let frame = transport.current_frame().max(0);
        let (generation_key, width, height, display_color_space) =
            match self.resolve_preview_generation_contract(snapshot, authoring, sequence) {
                Ok(contract) => contract,
                Err(blocker) => {
                    self.record_preview_gpu_output_blocker(&blocker);
                    self.scheduler.prune_obsolete();
                    return unavailable_gpu_candidate(PreviewUnavailability::blocked(
                        PreviewOutputStage::DisplayContract,
                        blocker.description(),
                    ));
                }
            };
        let color_context =
            match sequence.settings.root_program_color_context(authoring.color_environment()) {
                Ok(context) => context,
                Err(error) => {
                    self.record_preview_gpu_output_blocker(
                        &PreviewGpuOutputBlocker::UnsupportedFeature {
                            feature: "program_color_context".to_owned(),
                            reason: error.to_string(),
                        },
                    );
                    self.scheduler.prune_obsolete();
                    return unavailable_gpu_candidate(PreviewUnavailability::blocked(
                        PreviewOutputStage::ProgramOutput,
                        error.to_string(),
                    ));
                }
            };
        let Some(program_output_color_space) = color_context.output_color_space().color() else {
            self.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "program_output_identity".to_owned(),
                reason: format!(
                    "Program Output {:?} is not an encoded color identity",
                    color_context.output_color_space()
                ),
            });
            self.scheduler.prune_obsolete();
            return unavailable_gpu_candidate(PreviewUnavailability::blocked(
                PreviewOutputStage::ProgramOutput,
                format!(
                    "Program Output {:?} is not an encoded color identity",
                    color_context.output_color_space()
                ),
            ));
        };
        let monitor_adaptation = match RenderMonitorAdaptation::new(
            program_output_color_space,
            display_color_space,
            color_context.engine().clone(),
        ) {
            Ok(adaptation) => adaptation,
            Err(error) => {
                self.record_preview_gpu_output_blocker(
                    &PreviewGpuOutputBlocker::UnsupportedFeature {
                        feature: "monitor_adaptation".to_owned(),
                        reason: error.to_string(),
                    },
                );
                self.scheduler.prune_obsolete();
                return unavailable_gpu_candidate(PreviewUnavailability::blocked(
                    PreviewOutputStage::MonitorAdaptation,
                    error.to_string(),
                ));
            }
        };
        observation.next("candidate-generation");
        let generation_binding = self.activate_preview_generation(generation_key);
        let generation = match generation_binding {
            PreviewGenerationBinding::Current(generation)
            | PreviewGenerationBinding::Rotated(generation) => generation,
        };
        observation.next("candidate-promotion");
        let playback_intent = transport.playback_intent();
        if transport.is_successor_preparation()
            && self.execution.borrow().has_prepared_successor_for_intent(playback_intent)
        {
            self.scheduler.prune_obsolete();
            return PreviewGpuFrameState::Prepared;
        }
        let prepared_promotion = if transport.is_speculative_preparation()
            || self
                .execution
                .borrow()
                .exact_prepared_successor_gpu_output_key_for_intent(playback_intent)
                .is_some_and(|key| key.requires_auxiliary_revalidation)
        {
            None
        } else {
            self.execution
                .borrow_mut()
                .promote_prepared_successor_for_intent(playback_intent)
        }
        .or_else(|| {
            terminal_promotion.and_then(|promotion| {
                match &promotion {
                    PreviewPreparedPromotion::Gpu { key, .. } => {
                        self.execution.borrow_mut().output_for(key)?;
                    }
                    PreviewPreparedPromotion::Transparent => {}
                }
                Some(promotion)
            })
        });
        if let Some(prepared) = prepared_promotion {
            // A prepared GPU picture still needs actual Adapter publication.
            // Its future refill follows that commit through this same owner;
            // Priming and transparent candidates keep their existing path.
            observation.next("current-prefetch");
            match prepared {
                PreviewPreparedPromotion::Gpu { .. } => self.schedule_gpu_candidate_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                ),
                PreviewPreparedPromotion::Transparent => {
                    self.schedule_media_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                }
            }
            observation.next("current-prune");
            self.scheduler.prune_obsolete();
            return match prepared {
                PreviewPreparedPromotion::Gpu { already_visible, .. } => {
                    bump(&self.metrics.gpu_preview_candidate_current);
                    let ticket = self.playback_presentation_ticket(snapshot);
                    let candidate = if already_visible {
                        PreviewPresentationCandidate::already_visible((), ticket)
                    } else {
                        PreviewPresentationCandidate::new((), ticket)
                    };
                    PreviewGpuFrameState::Current(candidate)
                }
                PreviewPreparedPromotion::Transparent => self.transparent_gpu_candidate(snapshot),
            };
        }
        if transport.is_playing()
            && transport.demand().is_none()
            && !transport.is_speculative_preparation()
        {
            if transport.is_priming() {
                // Presenting the priming current frame consumes its Frame
                // Demand before bounded future-media preroll is necessarily
                // complete. This is not a terminal Late/Failed state. Viewer
                // generation freshness decides only whether an output remains
                // exactly publishable; it must not suppress media prefetch.
                self.execution.borrow_mut().set_pending(false);
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                if matches!(generation_binding, PreviewGenerationBinding::Current(_))
                    && self.execution.borrow().has_exact_current_output()
                {
                    bump(&self.metrics.gpu_preview_candidate_current);
                    return PreviewGpuFrameState::Current(
                        PreviewPresentationCandidate::already_visible(
                            (),
                            self.playback_presentation_ticket(snapshot),
                        ),
                    );
                }
                self.execution.borrow_mut().set_pending(true);
                bump(&self.metrics.gpu_preview_candidate_loading);
                self.last_gpu_loading_reason.set(Some("priming_without_demand"));
                return PreviewGpuFrameState::Loading;
            }
            if matches!(generation_binding, PreviewGenerationBinding::Current(_))
                && self.execution.borrow().has_exact_current_output()
            {
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                bump(&self.metrics.gpu_preview_candidate_current);
                return PreviewGpuFrameState::Current(
                    PreviewPresentationCandidate::already_visible(
                        (),
                        self.playback_presentation_ticket(snapshot),
                    ),
                );
            }
            // A terminal Late/Failed/Canceled fact consumed this frame's
            // authority. Retain any prior output as stale and wait for the
            // Playback Engine to issue another demand; a no-ticket retry must
            // never turn the rejected artifact into a current output.
            self.execution.borrow_mut().set_pending(true);
            self.scheduler.prune_obsolete();
            bump(&self.metrics.gpu_preview_candidate_loading);
            self.last_gpu_loading_reason.set(Some("playing_without_demand"));
            return PreviewGpuFrameState::Loading;
        }
        if !transport.is_playing()
            && matches!(generation_binding, PreviewGenerationBinding::Current(_))
            && self.execution.borrow().exact_current_output().is_some_and(|(key, _)| {
                !key.requires_auxiliary_revalidation
                    || self.can_reuse_auxiliary_gpu_output(snapshot, key, &monitor_adaptation)
            })
        {
            self.scheduler.prune_obsolete();
            self.try_release_settled_transport_media_residency();
            bump(&self.metrics.gpu_preview_candidate_current);
            return PreviewGpuFrameState::Current(PreviewPresentationCandidate::already_visible(
                (),
                self.playback_presentation_ticket(snapshot),
            ));
        }
        let evaluation_key = FrameEvaluationKey {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            author_generation: snapshot
                .authoring()
                .map(PreviewAuthoringSnapshot::author_generation)
                .unwrap_or(0),
            frame,
            width,
            height,
            runtime_scale: self.execution_scale(snapshot),
            raster_requirement: self.raster_requirement.get(),
            display_color_space,
            display_contract_identity: self.display_snapshot_identity.get(),
        };
        if !transport.is_playing()
            && let Some(proof) = self.evaluation_working_set.borrow().completed_for(evaluation_key)
            && !proof.output_key.requires_auxiliary_revalidation
        {
            let (tap, settings) = self.viewer_signal_monitoring.get();
            let key = proof
                .output_key
                .with_monitor_adaptation(&monitor_adaptation)
                .with_signal_monitoring(tap, settings);
            if self.execution.borrow_mut().output_for(&key).is_some() {
                self.execution.borrow_mut().set_presentation_quality(proof.presentation_quality);
                self.scheduler.prune_obsolete();
                bump(&self.metrics.gpu_preview_candidate_current);
                return PreviewGpuFrameState::Current(
                    PreviewPresentationCandidate::already_visible(
                        (),
                        self.playback_presentation_ticket(snapshot),
                    ),
                );
            }
        }
        let evaluation_started = Instant::now();
        let resolution = self.acquire_frame_evaluation(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            width,
            height,
            color_context,
            evaluation_key,
        );
        let evaluation_us = app_duration_us(evaluation_started.elapsed());
        let resolved = match resolution {
            FrameResolutionOutcome::Ready(evaluation) => {
                self.execution
                    .borrow_mut()
                    .set_presentation_quality(evaluation.presentation_quality());
                // The GPU output identity overlays the monitor adaptation on
                // the evaluation's plan identity; the shared evaluation stays
                // display-independent.
                let (monitoring_tap, monitoring_settings) = self.viewer_signal_monitoring.get();
                let cache_key = evaluation
                    .output_key
                    .with_monitor_adaptation(&monitor_adaptation)
                    .with_signal_monitoring(monitoring_tap, monitoring_settings);
                self.evaluation_working_set.borrow_mut().bind_gpu_output(
                    evaluation_key,
                    cache_key.clone(),
                    playback_intent,
                );
                let cache_reusable =
                    matches!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable);
                if transport.is_lookahead_preparation()
                    && cache_reusable
                    && self
                        .execution
                        .borrow()
                        .exact_current_output()
                        .is_some_and(|(current, _)| current == &cache_key)
                {
                    self.scheduler.prune_obsolete();
                    return PreviewGpuFrameState::Prepared;
                }
                if transport.is_successor_preparation()
                    && cache_reusable
                    && self
                        .execution
                        .borrow_mut()
                        .prepare_successor_from_current(playback_intent, &cache_key)
                {
                    self.scheduler.prune_obsolete();
                    return PreviewGpuFrameState::Prepared;
                }
                let prepared_content = if cache_reusable && !transport.is_speculative_preparation()
                {
                    self.execution.borrow_mut().promote_prepared_output_for_key(&cache_key)
                } else {
                    None
                };
                if let Some(PreviewPreparedPromotion::Gpu { already_visible, .. }) =
                    prepared_content
                {
                    self.schedule_gpu_candidate_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    bump(&self.metrics.gpu_preview_candidate_current);
                    let ticket = self.playback_presentation_ticket(snapshot);
                    return PreviewGpuFrameState::Current(if already_visible {
                        PreviewPresentationCandidate::already_visible((), ticket)
                    } else {
                        PreviewPresentationCandidate::new((), ticket)
                    });
                }
                if cache_reusable && self.execution.borrow_mut().output_for(&cache_key).is_some() {
                    self.schedule_gpu_candidate_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    self.try_release_settled_transport_media_residency();
                    bump(&self.metrics.gpu_preview_candidate_current);
                    return PreviewGpuFrameState::Current(
                        PreviewPresentationCandidate::already_visible(
                            (),
                            self.playback_presentation_ticket(snapshot),
                        ),
                    );
                }
                ResolvedPlanView::from_evaluation(
                    &evaluation,
                    cache_key,
                    evaluation
                        .output_key
                        .with_signal_monitoring(monitoring_tap, monitoring_settings),
                    cache_reusable,
                )
            }
            FrameResolutionOutcome::Empty => {
                if transport.is_lookahead_preparation() {
                    self.scheduler.prune_obsolete();
                    return PreviewGpuFrameState::Prepared;
                }
                if transport.is_successor_preparation() {
                    self.execution
                        .borrow_mut()
                        .register_prepared_transparent_successor(playback_intent);
                    self.scheduler.prune_obsolete();
                    return PreviewGpuFrameState::Prepared;
                }
                let decision = self.execution.borrow_mut().plan_candidate(None);
                self.execution
                    .borrow_mut()
                    .set_presentation_quality(mondrian_playback::FramePresentationQuality::Ready);
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                debug_assert!(matches!(decision, PreviewCandidateDecision::Unavailable));
                return self.transparent_gpu_candidate(snapshot);
            }
            FrameResolutionOutcome::Pending(dependency) => {
                let retryable_admission = matches!(
                    dependency,
                    crate::app::preview_timeline_execution::PreviewTimelinePendingDependency::Media {
                        wait: crate::app::preview_timeline_execution::PreviewTimelineMediaWait::RetryAdmission,
                        ..
                    }
                );
                let decision = self.execution.borrow_mut().plan_candidate(None);
                self.last_gpu_loading_reason.set(Some(match dependency {
                    crate::app::preview_timeline_execution::PreviewTimelinePendingDependency::Media { .. } => "timeline_media",
                    crate::app::preview_timeline_execution::PreviewTimelinePendingDependency::BasicTitle(_) => "timeline_basic_title",
                    crate::app::preview_timeline_execution::PreviewTimelinePendingDependency::Temporal { .. } => "timeline_temporal",
                    crate::app::preview_timeline_execution::PreviewTimelinePendingDependency::Execution { .. } => "timeline_execution",
                }));
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                // Prefetch planning can cancel or supersede the exact owner
                // that current Timeline evaluation just rebound to. Publish
                // an edge while the waiter is still retained; the ordinary
                // poll consumes it and authorizes exactly one re-evaluation.
                self.publish_media_retry_if_actionable();
                return match decision {
                    PreviewCandidateDecision::Loading => {
                        bump(&self.metrics.gpu_preview_candidate_loading);
                        PreviewGpuFrameState::Loading
                    }
                    PreviewCandidateDecision::Unavailable => {
                        if retryable_admission {
                            bump(&self.metrics.gpu_preview_candidate_loading);
                            PreviewGpuFrameState::Loading
                        } else {
                            unavailable_gpu_candidate(PreviewUnavailability::failed(
                                PreviewOutputStage::TimelineEvaluation,
                                "Timeline reported pending media without registering pending work",
                            ))
                        }
                    }
                    PreviewCandidateDecision::Current | PreviewCandidateDecision::Execute(_) => {
                        unreachable!("unresolved preview intent cannot select an output")
                    }
                };
            }
            FrameResolutionOutcome::Unavailable(reason) => {
                let _ = self.execution.borrow_mut().plan_candidate(None);
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                return unavailable_gpu_candidate(reason);
            }
        };
        if self.viewer_cpu_fallback_active.get() {
            if let Some(reason) = self.viewer_cpu_fallback_display_unavailability(snapshot) {
                self.scheduler.prune_obsolete();
                return unavailable_gpu_candidate(reason);
            }
            let state = self.schedule_cpu_fallback(
                snapshot,
                &resolved,
                width,
                height,
                transport.is_speculative_preparation(),
                super::preview_cpu_fallback_task::PreviewCpuOutputTarget::Raster,
            );
            self.schedule_media_prefetches(snapshot, proxy_demands, sequence, frame, width, height);
            self.scheduler.prune_obsolete();
            return state;
        }
        let completed_attempt = {
            let in_flight = self.cpu_fallback_in_flight.borrow();
            let matching = in_flight.as_ref().filter(|pending| {
                pending.attempt.target
                    == super::preview_cpu_fallback_task::PreviewCpuOutputTarget::WorkingGpu
                    && pending.attempt.generation == generation
                    && pending.attempt.epoch == transport.epoch()
                    && pending.attempt.semantic_key == resolved.cache_key
                    && pending.attempt.intent == playback_intent
            });
            match matching {
                Some(pending) if pending.completion.is_some() => Some(pending.attempt.clone()),
                Some(_) => {
                    // The exact candidate already selected the scalar route. Its
                    // CPU owner will publish the working frame into this slot.
                    drop(in_flight);
                    self.schedule_media_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    return PreviewGpuFrameState::Loading;
                }
                None => None,
            }
        };
        if let Some(attempt) = &completed_attempt
            && self.defer_expired_cpu_preparation(attempt, transport, Instant::now())
        {
            return PreviewGpuFrameState::Loading;
        }
        let mut media_residency_guards = resolved_preview_media_residency(&resolved.elements);
        let mut native_frame_origins = None;
        let owned_working = if let Some(attempt) = &completed_attempt {
            let frame = if attempt.reusable {
                self.frame_store.borrow_mut().viewer_working_frame(&attempt.output_key)
            } else {
                self.frame_store.borrow_mut().detach_viewer_working_frame(&attempt.output_key)
            };
            native_frame_origins =
                self.cpu_fallback_in_flight.borrow_mut().take().and_then(|pending| {
                    match pending.completion? {
                        PreviewCpuFallbackCompletion::WorkingGpu { native_frames, .. } => {
                            native_frames
                        }
                        PreviewCpuFallbackCompletion::Raster { .. } => None,
                    }
                });
            if frame.is_none() {
                return self.unavailable_gpu_candidate_with_retention(
                    PreviewUnavailability::failed(
                        PreviewOutputStage::GpuComposite,
                        "Exact CPU working completion was retired before GPU consumption",
                    ),
                    transport.is_speculative_preparation(),
                );
            }
            frame
        } else if let Some(working) = &resolved.working {
            Some(working.clone())
        } else if resolved.cache_reusable {
            self.frame_store.borrow_mut().viewer_working_frame(&resolved.cache_key)
        } else {
            None
        };
        let retains_cpu_feedback = completed_attempt.is_some()
            || (owned_working.is_some()
                && self.current_processor_feedback_scope.get()
                    == Some(
                        super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
                            &resolved.cache_key,
                            generation,
                            transport.epoch(),
                        ),
                    ));
        // Keep the pixel payload and its charge in one owner across every
        // fallible output/layer preparation branch. Layer clones share its Arc.
        let owned_working =
            match owned_working {
                Some(owned) => Some(owned),
                None => {
                    let disk_frame = resolved
                        .cache_reusable
                        .then(|| {
                            resolved.render_cache_identity.and_then(|identity| {
                                self.timeline_render_cache.borrow().ready_frame(identity)
                            })
                        })
                        .flatten();
                    if let Some(frame) = disk_frame {
                        let bytes = frame
                            .rgba_f32()
                            .data
                            .capacity()
                            .checked_mul(std::mem::size_of::<[f32; 4]>());
                        let resource = bytes.and_then(|bytes| {
                            self.frame_store
                                .borrow_mut()
                                .reserve_working_result(bytes)
                                .and_then(|work| work.finish(bytes).ok())
                        });
                        let Some(resource) = resource else {
                            return self.unavailable_gpu_candidate_with_retention(
                            PreviewUnavailability::blocked(PreviewOutputStage::TimelineComposite,
                                "Cached working pixels exceed their shared live residency grant"),
                            transport.is_speculative_preparation());
                        };
                        Some(super::preview_frame_store::PreviewOwnedWorkingFrame::new(
                            frame, resource,
                        ))
                    } else {
                        None
                    }
                }
            };
        let owned_working = match owned_working
            .map(|owned| self.frame_store.borrow_mut().prepare_working_for_presentation(owned))
            .transpose()
        {
            Ok(owned) => owned,
            Err(reason) => {
                return self.unavailable_gpu_candidate_with_retention(
                    reason,
                    transport.is_speculative_preparation(),
                );
            }
        };
        if owned_working.is_some() {
            media_residency_guards.clear();
        }
        let mut cache_key = completed_attempt.as_ref().map_or_else(
            || resolved.cache_key.clone(),
            |attempt| attempt.output_key.clone(),
        );
        let program_output_boundary =
            match output_boundary_from_color_context(&resolved.color_context) {
                Ok(boundary) => boundary,
                Err(error) => {
                    return unavailable_gpu_candidate(error.unavailability());
                }
            };
        let decode_execution = resolved_preview_decode_execution(&resolved.elements);
        let heterogeneous_decision = self.heterogeneous_effect_decision.get();
        let layer_preparation_started = Instant::now();
        let viewer_sampling = ViewerSampling {
            canvas: resolved.sampling,
            runtime: evaluation_key.runtime_scale,
        };
        let mut auxiliary_work_reservation = None;
        let prepared_gpu_layers = {
            let mut scratch = self.scratch.borrow_mut();
            match owned_working.as_ref() {
                Some(owned) => gpu_layer_for_cached_working((**owned).clone(), &mut scratch)
                    .map(|layer| PreparedPreviewViewerGpuLayers::Ordinary { layers: vec![layer] })
                    .map_err(|reason| (Some(reason), format!("cached working frame: {reason:?}"))),
                None if resolved.approximation.needs_root_cpu() => Err((
                    Some(GpuCompositingBlockerReason::EffectRequiresCpu),
                    "interactive effect approximation uses the complete CPU image route".into(),
                )),
                None => prepare_gpu_composite_layers_with_heterogeneous_effects(
                    &resolved.elements,
                    resolved.color_context.working_color_space(),
                    viewer_sampling,
                    &mut scratch,
                    heterogeneous_decision.cpu_prefix_grant(),
                    &[],
                    mondrian_effects::EffectFrameExtent::new(width, height),
                )
                .and_then(|prepared| {
                    let layers = match &prepared {
                        PreparedPreviewViewerGpuLayers::Ordinary { layers }
                        | PreparedPreviewViewerGpuLayers::Heterogeneous { layers, .. } => layers,
                    };
                    if let Some(reason) =
                        mondrian_renderer::viewer_gpu_alpha_composite_blocker(layers, width, height)
                    {
                        return Err(PreviewViewerGpuLayerPreparationError::Compositing { reason });
                    }
                    Ok(prepared)
                })
                .map_err(|error| {
                    let blocker = match &error {
                        PreviewViewerGpuLayerPreparationError::Compositing { reason } => {
                            Some(*reason)
                        }
                        _ => None,
                    };
                    let requires_cpu =
                        blocker.or(Some(GpuCompositingBlockerReason::EffectRequiresCpu));
                    let required = super::preview_auxiliary::resolved_auxiliary_working_bytes(
                        &resolved.elements,
                    )
                    .map_err(|error| (requires_cpu, error.to_string()))?;
                    auxiliary_work_reservation =
                        super::preview_auxiliary::reserve_auxiliary_working_set(
                            &mut self.frame_store.borrow_mut(),
                            required,
                        )
                        .map_err(|reason| (requires_cpu, reason.detail().to_owned()))?;
                    let registered = super::preview_auxiliary::prepare_viewer_auxiliary_rasters(
                        &resolved.elements,
                        &mut scratch,
                    )
                    .map_err(|error| (requires_cpu, error.to_string()))?;
                    prepare_gpu_composite_layers_with_heterogeneous_effects(
                        &resolved.elements,
                        resolved.color_context.working_color_space(),
                        viewer_sampling,
                        &mut scratch,
                        heterogeneous_decision.cpu_prefix_grant(),
                        &registered,
                        mondrian_effects::EffectFrameExtent::new(width, height),
                    )
                    .map_err(|error| {
                        let blocker = match &error {
                            PreviewViewerGpuLayerPreparationError::Compositing { reason } => {
                                Some(*reason)
                            }
                            _ => None,
                        };
                        (blocker, error.to_string())
                    })
                })
                .or_else(|nested| nested),
            }
        };
        let prepared_gpu_layers = match prepared_gpu_layers {
            Ok(prepared) => prepared,
            Err((
                Some(
                    reason @ (GpuCompositingBlockerReason::EffectRequiresCpu
                    | GpuCompositingBlockerReason::AlphaRequiresCpu),
                ),
                _,
            )) => {
                if reason == GpuCompositingBlockerReason::AlphaRequiresCpu {
                    self.record_gpu_compositing(GpuCompositingDiagnostics {
                        first_blocker: Some(reason),
                        ..GpuCompositingDiagnostics::default()
                    });
                }
                let state = self.schedule_cpu_fallback(
                    snapshot,
                    &resolved,
                    width,
                    height,
                    transport.is_speculative_preparation(),
                    super::preview_cpu_fallback_task::PreviewCpuOutputTarget::WorkingGpu,
                );
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                return state;
            }
            Err((blocker, detail)) => {
                self.record_gpu_compositing(GpuCompositingDiagnostics {
                    first_blocker: blocker,
                    ..GpuCompositingDiagnostics::default()
                });
                self.schedule_media_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                return unavailable_gpu_candidate(PreviewUnavailability::blocked(
                    PreviewOutputStage::GpuComposite,
                    detail,
                ));
            }
        };
        let layer_preparation_us = app_duration_us(layer_preparation_started.elapsed());

        let (layers, heterogeneous_execution) = match prepared_gpu_layers {
            PreparedPreviewViewerGpuLayers::Ordinary { layers } => {
                if !transport.is_speculative_preparation() && !retains_cpu_feedback {
                    self.retire_processor_feedback_view();
                }
                (layers, None)
            }
            PreparedPreviewViewerGpuLayers::Heterogeneous { layers, cpu_prefix, continuations } => {
                let visual_fingerprint = if resolved.cache_reusable {
                    cache_key.plan_identity.semantic_fingerprint()
                } else {
                    // An Uncacheable graph may keep one in-progress attempt
                    // stable across UI polls, but it must never rebound work
                    // across Preview generations merely because its semantic
                    // graph fingerprint is unchanged.
                    let mut identity = PreviewSemanticIdentityBuilder::new(
                        b"mondrian.preview.visual-execution-attempt.v1",
                    );
                    cache_key.plan_identity.hash(&mut identity);
                    generation.hash(&mut identity);
                    identity.finish_identity().semantic_fingerprint()
                };
                let visual_key =
                    VisualExecutionTaskKey::from_complete_semantic_fingerprint(visual_fingerprint);
                let processor_scope =
                    super::preview_processor_feedback::PreviewProcessorFeedbackScope {
                        key: Some(
                            super::preview_processor_feedback::PreviewProcessorWorkKey::Visual(
                                visual_key,
                            ),
                        ),
                        generation,
                        epoch: transport.epoch(),
                    };
                if !transport.is_speculative_preparation() {
                    self.bind_current_processor_feedback_scope(processor_scope);
                }
                if self.visual_execution_health_failed.get() {
                    self.schedule_media_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    return unavailable_gpu_candidate(PreviewUnavailability::failed(
                        PreviewOutputStage::GpuComposite,
                        "Preview visual execution worker terminated",
                    ));
                }
                if let Some(failure) = self
                    .visual_failures
                    .borrow()
                    .get(&visual_key)
                    .filter(|failure| !failure.retry_is_ready())
                    .cloned()
                {
                    let reason = failure.unavailability(PreviewOutputStage::GpuComposite);
                    if !transport.is_speculative_preparation()
                        && let Some(receipt) = failure.blocked
                    {
                        let mut feedback = mondrian_effects::EffectProcessorFeedbackBatch::new();
                        if feedback.push((*receipt).clone()).is_ok() {
                            *self.pending_processor_feedback.borrow_mut() = Some(
                                super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                                    scope: processor_scope,
                                    feedback,
                                },
                            );
                        }
                    }
                    self.schedule_media_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    return unavailable_gpu_candidate(reason);
                }

                let ready = self.visual_ready.borrow_mut().remove(&visual_key);
                let ready = ready.filter(|ready| {
                    ready.generation() == generation && ready.epoch() == transport.epoch()
                });
                let Some(ready) = ready else {
                    let decision = heterogeneous_decision;
                    let access_intent = media_preview_viewer_access_intent(
                        transport.is_playing(),
                        transport.seek_source(),
                    );
                    let access_mode = media_preview_access_mode_for_intent(access_intent);
                    let work_class = media_preview_frame_work_class(access_mode);
                    let demand = transport.is_playing().then(|| transport.demand()).flatten();
                    let gpu_grant = decision.gpu_continuation_grant();
                    if let Err(error) = cpu_prefix.validate_gpu_recording_grant(gpu_grant) {
                        if let Some(demand) = demand {
                            self.queue_visual_terminal_candidate(
                                mondrian_playback::FrameDeliveryCandidate::for_demand(
                                    demand.identity(),
                                    mondrian_playback::FrameDeliveryKind::Failed,
                                ),
                            );
                        }
                        self.schedule_media_prefetches(
                            snapshot,
                            proxy_demands,
                            sequence,
                            frame,
                            width,
                            height,
                        );
                        self.scheduler.prune_obsolete();
                        return unavailable_gpu_candidate(PreviewUnavailability::failed(
                            PreviewOutputStage::GpuComposite,
                            format!("Preview heterogeneous GPU admission failed: {error}"),
                        ));
                    }
                    let Some(task) = self.visual_execution.as_ref() else {
                        let detail = self
                            .visual_execution_start_failure
                            .as_deref()
                            .unwrap_or("Preview visual execution worker is unavailable");
                        if let Some(demand) = demand {
                            self.queue_visual_terminal_candidate(
                                mondrian_playback::FrameDeliveryCandidate::for_demand(
                                    demand.identity(),
                                    mondrian_playback::FrameDeliveryKind::Failed,
                                ),
                            );
                        }
                        self.schedule_media_prefetches(
                            snapshot,
                            proxy_demands,
                            sequence,
                            frame,
                            width,
                            height,
                        );
                        self.scheduler.prune_obsolete();
                        return unavailable_gpu_candidate(PreviewUnavailability::failed(
                            PreviewOutputStage::GpuComposite,
                            detail,
                        ));
                    };
                    let sampled_at = Instant::now();
                    let deadline = demand
                        .and_then(|demand| demand.adapter_deadline())
                        .map(|deadline| task.project_adapter_deadline(deadline, sampled_at));
                    let gui_work =
                        self.native_visual_gui_work(snapshot, sequence.id, processor_scope);
                    let refresh =
                        gui_work.as_ref().is_some_and(|work| work.carries_editor_refresh());
                    let admission = VisualExecutionAdmission::new(
                        visual_key,
                        generation,
                        if transport.is_speculative_preparation() {
                            mondrian_playback::FrameWorkPriority::Prefetch
                        } else {
                            mondrian_playback::FrameWorkPriority::Current
                        },
                        work_class,
                        demand.map(|demand| demand.identity()),
                        deadline,
                        VisualExecutionTaskPayload::heterogeneous_cpu_prefix_batch(
                            transport.epoch(),
                            cpu_prefix.with_native_frontier(
                                self.effect_frontier_device.borrow().clone(),
                                gpu_grant,
                            ),
                            gpu_grant,
                            std::mem::take(&mut media_residency_guards),
                        )
                        .with_processor_sources(
                            resolved.processor_source_work(self.media_source_work_policy(snapshot)),
                        )
                        .with_viewer_edit_confirmation(self.viewer_edit_confirmation_for(
                            snapshot,
                            super::preview_viewer_overlay::ViewerOverlayWorker::VisualExecution,
                        ))
                        .with_native_gui_work(gui_work),
                    );
                    let submission = task.submit(admission);
                    if matches!(
                        submission,
                        mondrian_playback::FrameWorkSubmission::Queued { .. }
                            | mondrian_playback::FrameWorkSubmission::UpdatedQueued { .. }
                    ) {
                        self.pending_native_visual_gui_refresh.set(None);
                        if refresh {
                            self.admit_editor_refresh(processor_scope, snapshot);
                        }
                    }
                    self.execution.borrow_mut().set_pending(true);
                    self.schedule_media_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    return match submission {
                        mondrian_playback::FrameWorkSubmission::Queued { .. }
                        | mondrian_playback::FrameWorkSubmission::UpdatedQueued { .. }
                        | mondrian_playback::FrameWorkSubmission::ReusedInFlight
                        | mondrian_playback::FrameWorkSubmission::DroppedBackpressure => {
                            bump(&self.metrics.gpu_preview_candidate_loading);
                            self.last_gpu_loading_reason.set(Some("visual_execution"));
                            PreviewGpuFrameState::Loading
                        }
                        mondrian_playback::FrameWorkSubmission::DroppedObsoleteGeneration => {
                            self.execution.borrow_mut().set_pending(false);
                            if let Some(demand) = demand {
                                self.queue_visual_terminal_candidate(
                                    mondrian_playback::FrameDeliveryCandidate::for_demand(
                                        demand.identity(),
                                        mondrian_playback::FrameDeliveryKind::Canceled,
                                    ),
                                );
                            }
                            unavailable_gpu_candidate(PreviewUnavailability::failed(
                                PreviewOutputStage::GpuComposite,
                                "Preview visual execution generation was superseded before admission",
                            ))
                        }
                        mondrian_playback::FrameWorkSubmission::DroppedInvalidClass
                        | mondrian_playback::FrameWorkSubmission::Closed => {
                            self.execution.borrow_mut().set_pending(false);
                            if let Some(demand) = demand {
                                self.queue_visual_terminal_candidate(
                                    mondrian_playback::FrameDeliveryCandidate::for_demand(
                                        demand.identity(),
                                        mondrian_playback::FrameDeliveryKind::Failed,
                                    ),
                                );
                            }
                            unavailable_gpu_candidate(PreviewUnavailability::failed(
                                PreviewOutputStage::GpuComposite,
                                "Preview visual execution Broker rejected current work",
                            ))
                        }
                    };
                };

                self.complete_editor_refresh(processor_scope);
                let observe_feedback = !transport.is_speculative_preparation()
                    && ready.feedback_observation_is_active();
                let (output, lease) = ready.into_parts();
                let (mut output, gpu_grant, async_media_residency_guards) =
                    output.into_heterogeneous_cpu_prefix_batch();
                media_residency_guards.extend(async_media_residency_guards);
                let completions = output.completions();
                if completions.len() != continuations.len()
                    || completions.iter().zip(continuations.iter()).any(
                        |(completion, continuation)| completion.address() != continuation.address(),
                    )
                {
                    let disposition = self.visual_gpu_failure_disposition(lease.fail_gpu());
                    self.queue_visual_terminal_disposition(disposition);
                    self.schedule_media_prefetches(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        width,
                        height,
                    );
                    self.scheduler.prune_obsolete();
                    return unavailable_gpu_candidate(PreviewUnavailability::failed(
                        PreviewOutputStage::GpuComposite,
                        "heterogeneous CPU completions do not match Viewer continuation addresses",
                    ));
                }
                if observe_feedback {
                    let mut origins =
                        super::preview_execution::PreviewNativeFrameOrigins::new(snapshot);
                    let mut placements = continuations.iter();
                    if let Ok(feedback) = output.take_processor_feedback(|address, source| {
                        let placement =
                            placements.next().expect("validated CPU continuation count");
                        debug_assert_eq!(placement.address(), address);
                        if let Some(origins) = &mut origins
                            && let Some(projection) = placement.layer_projection([width, height])
                        {
                            origins.observe_layer(projection, source.iter());
                        }
                    }) {
                        native_frame_origins =
                            origins.and_then(|origins| origins.retain_unique(&feedback));
                        *self.pending_processor_feedback.borrow_mut() = Some(
                            super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                                scope: processor_scope,
                                feedback,
                            },
                        );
                    }
                }
                let inputs = output
                    .into_completions()
                    .into_vec()
                    .into_iter()
                    .zip(continuations.into_vec())
                    .map(|(completion, continuation)| {
                        let (_, completion) = completion.into_parts();
                        ViewerHeterogeneousGpuInput {
                            request: continuation.gpu_continuation_request(generation, gpu_grant),
                            completion,
                        }
                    })
                    .collect();
                let execution = match PreviewGpuHeterogeneousExecution::new(
                    inputs,
                    lease,
                    resolved.cache_reusable,
                ) {
                    Ok(execution) => execution,
                    Err((error, lease)) => {
                        let disposition = self.visual_gpu_failure_disposition(lease.fail_gpu());
                        self.queue_visual_terminal_disposition(disposition);
                        self.schedule_media_prefetches(
                            snapshot,
                            proxy_demands,
                            sequence,
                            frame,
                            width,
                            height,
                        );
                        self.scheduler.prune_obsolete();
                        return unavailable_gpu_candidate(PreviewUnavailability::failed(
                            PreviewOutputStage::GpuComposite,
                            error.to_string(),
                        ));
                    }
                };
                (layers, Some(execution))
            }
        };
        self.record_composite(TimelineCompositeDiagnostics {
            elements: resolved.elements.len() as u64,
            float_linear_composites: 1,
            ..TimelineCompositeDiagnostics::default()
        });
        let working_input = PreviewGpuWorkingInput::GpuComposite { layers };
        let candidate_decision = completed_attempt
            .as_ref()
            .and_then(|attempt| attempt.candidate_id)
            .map(PreviewCandidateDecision::Execute)
            .unwrap_or_else(|| {
                self.execution
                    .borrow_mut()
                    .plan_candidate_with_reuse(Some(&cache_key), resolved.cache_reusable)
            });
        let candidate_id = match candidate_decision {
            PreviewCandidateDecision::Current => {
                self.schedule_gpu_candidate_prefetches(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    width,
                    height,
                );
                self.scheduler.prune_obsolete();
                self.try_release_settled_transport_media_residency();
                bump(&self.metrics.gpu_preview_candidate_current);
                return PreviewGpuFrameState::Current(
                    PreviewPresentationCandidate::already_visible(
                        (),
                        self.playback_presentation_ticket(snapshot),
                    ),
                );
            }
            PreviewCandidateDecision::Execute(candidate_id) => candidate_id,
            PreviewCandidateDecision::Loading | PreviewCandidateDecision::Unavailable => {
                unreachable!("a resolved Viewer plan must select current output or execution")
            }
        };
        if !resolved.cache_reusable && completed_attempt.is_none() {
            cache_key = cache_key.with_execution_nonce(candidate_id);
        }
        let prefetch_started = Instant::now();
        self.schedule_gpu_candidate_prefetches(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            width,
            height,
        );
        let prefetch_us = app_duration_us(prefetch_started.elapsed());
        self.scheduler.prune_obsolete();
        if transport.is_speculative_preparation() {
            tracing::debug!(
                frame,
                candidate_id,
                generation,
                ?playback_intent,
                preamble_us,
                evaluation_us,
                layer_preparation_us,
                prefetch_us,
                total_us = app_duration_us(candidate_started.elapsed()),
                "completed speculative Preview GPU candidate stages"
            );
        }
        bump(&self.metrics.gpu_preview_candidate_ready);
        add_cell(
            &self.metrics.gpu_preview_candidate_pixels,
            (width as u64).saturating_mul(height as u64),
        );
        use crate::app::preview_execution::{
            PreviewGpuCandidate, PreviewGpuFramePurpose, PreviewGpuResidency,
        };
        let quality = self.execution.borrow().presentation_quality();
        let purpose = if transport.is_speculative_preparation() {
            PreviewGpuFramePurpose::SuccessorPreparation
        } else {
            PreviewGpuFramePurpose::Current(snapshot.presentation_ticket(quality))
        };
        let candidate = PreviewGpuCandidate {
            candidate_id,
            generation,
            purpose,
            playback_intent,
            quality,
        };
        let residency = PreviewGpuResidency {
            _media: media_residency_guards,
            _working: owned_working.as_ref().map(|owned| owned.resource().clone()),
            _auxiliary: auxiliary_work_reservation,
        };
        PreviewGpuFrameState::Ready(Box::new(
            PreviewGpuFrame::new(
                cache_key,
                sequence.id,
                frame,
                Resolution { width, height },
                resolved.color_context.working_color_space(),
                working_input,
                program_output_boundary,
                monitor_adaptation,
                candidate,
                decode_execution,
                heterogeneous_execution,
                residency,
            )
            .with_native_frame_origins(native_frame_origins),
        ))
    }

    /// Bind one exact speculative frame, or resume one held current candidate,
    /// without repeating Timeline, effect, or media work. Current candidates
    /// retain their original ticket and cannot acquire a replacement demand.
    ///
    /// Generation and complete playback intent are both required. A resize,
    /// authoring change, display-contract change, seek, or quality rotation
    /// therefore retires the staged artifact instead of publishing it under a
    /// different execution contract.
    pub(crate) fn bind_staged_gpu_frame_for_current(
        &self,
        mut frame: Box<PreviewGpuFrame>,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> Option<Box<PreviewGpuFrame>> {
        if self.visual_program_authoring_session.get() != snapshot.authoring_session_id()
            || self.last_committed_relink.get() != snapshot.last_committed_relink()
        {
            return None;
        }
        let authoring = snapshot.authoring()?;
        let sequence = authoring.active_sequence()?;
        let (generation_key, _, _, _) =
            self.resolve_preview_generation_contract(snapshot, authoring, sequence).ok()?;
        let intent = snapshot.transport().playback_intent();
        let execution = self.execution.borrow();
        if !execution.is_current_generation_key(&generation_key)
            || frame.generation() != execution.generation()
            || frame.playback_intent() != intent
        {
            return None;
        }
        drop(execution);
        let ticket = snapshot.presentation_ticket(frame.presentation_quality())?;
        if !frame.is_successor_preparation() {
            // Resume the same current candidate, including its Broker lease.
            // A replacement demand cannot renew this original opaque ticket.
            return (frame.presentation_ticket() == Some(ticket)).then_some(frame);
        }
        if frame.has_heterogeneous_gpu_execution() {
            return None;
        }
        self.scheduler.synchronize_playback_current_demand(ticket.identity());
        frame.bind_current_presentation(ticket);
        Some(frame)
    }

    /// Consume only an exact terminal successor before transport cancellation.
    /// This changes no physical presentation: the ordinary promotion result still
    /// carries its original already-visible flag and receives the current ticket.
    fn promote_terminal_output_before_retirement(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> Option<PreviewPreparedPromotion<ViewerPreviewCacheKey>> {
        let transport = snapshot.transport();
        if !transport.is_ended() || transport.is_speculative_preparation() {
            return None;
        }
        // External author/effect dependency changes must invalidate the old
        // prepared artifact before its generation can be reused.
        self.apply_visual_dependency_refreshes().ok()?;
        let authoring = snapshot.authoring()?;
        let sequence = authoring.active_sequence()?;
        let (next, _, _, _) =
            self.resolve_preview_generation_contract(snapshot, authoring, sequence).ok()?;
        let mut execution = self.execution.borrow_mut();
        let previous = execution.current_generation_key()?;
        if !previous.playing
            || previous.playback_epoch != Some(transport.epoch())
            || previous.sequence_id != next.sequence_id
            || previous.sequence_revision != next.sequence_revision
            || previous.project_author_generation != next.project_author_generation
            || previous.display_contract_identity != next.display_contract_identity
            || previous.raster_requirement != next.raster_requirement
            || previous.width != next.width
            || previous.height != next.height
            || previous.display_color_space != next.display_color_space
        {
            return None;
        }
        if execution
            .exact_prepared_successor_gpu_output_key_for_intent(transport.playback_intent())
            .is_some_and(|key| key.requires_auxiliary_revalidation)
        {
            return None;
        }
        execution.promote_prepared_successor_for_intent(transport.playback_intent())
    }

    fn resolve_preview_generation_contract(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        authoring: &PreviewAuthoringSnapshot<'_>,
        sequence: &Sequence,
    ) -> std::result::Result<
        (ViewerPreviewGenerationKey, u32, u32, ColorSpace),
        PreviewGpuOutputBlocker,
    > {
        let frame = snapshot.transport().current_frame().max(0);
        let (width, height) = self.execution_dimensions(snapshot, sequence);
        let display_snapshot = self.display_snapshot.borrow();
        let display_color_space = preview_display_color_space(
            sequence,
            authoring.color_environment().engine(),
            snapshot.viewer_display(),
            display_snapshot.as_ref(),
        )?;
        let key = ViewerPreviewGenerationKey::from_snapshot(
            snapshot,
            sequence,
            frame,
            width,
            height,
            display_color_space,
            self.display_snapshot_identity.get(),
            self.raster_requirement.get(),
        );
        Ok((key, width, height, display_color_space))
    }

    /// Build the exact ticket that a Presentation Adapter may complete only
    /// after it makes the current output usable.
    pub(crate) fn playback_presentation_ticket(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> Option<mondrian_playback::FramePresentationTicket> {
        snapshot.presentation_ticket(self.execution.borrow().presentation_quality())
    }

    /// Commit a fully prepared GPU output made usable by the active Adapter.
    ///
    /// Output validation and every fallible operation must precede the
    /// presentation commit seam. Registration is therefore an infallible,
    /// bounded current-output replacement plus one metric update. In
    /// particular, it must not prune work or release decoded-media residency;
    /// the Adapter performs that maintenance only after presentation
    /// finalization returns `Presented` or `NoDemand`.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn register_gpu_output(&self, output_key: PreviewOutputKey, output: O) {
        self.execution.borrow_mut().register_output(output_key, output);
        bump(&self.metrics.gpu_preview_external_frames_registered);
    }

    /// Register a Window presentation and its original native prefix work in
    /// the same authoritative output slot, after Playback accepts publication.
    pub(crate) fn register_viewer_gpu_frame(&self, frame: &PreviewGpuFrame, output: O) {
        self.execution
            .borrow_mut()
            .register_viewer_frame(frame.output_key.clone(), output, frame);
        bump(&self.metrics.gpu_preview_external_frames_registered);
    }

    pub(crate) fn presented_native_frame(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        visible_artifact: impl FnOnce(&O) -> bool,
    ) -> Option<super::preview_viewer_overlay::PresentedOpenFxFrame> {
        self.execution.borrow().native_frame_for_presented_output(
            snapshot,
            occurrence,
            visible_artifact,
        )
    }

    pub(crate) fn presented_raster_native_frame(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        visible_picture_key: &str,
    ) -> Option<super::preview_viewer_overlay::PresentedOpenFxFrame> {
        if !self.viewer_cpu_fallback_active.get() {
            return None;
        }
        let pending = self.cpu_fallback_in_flight.borrow();
        let pending = pending.as_ref()?;
        let transport = snapshot.transport();
        if pending.attempt.generation != self.execution.borrow().generation()
            || pending.attempt.epoch != transport.epoch()
            || pending.attempt.intent != transport.playback_intent()
        {
            return None;
        }
        let PreviewCpuFallbackCompletion::Raster {
            native_frames: Some((picture_key, native_frames)),
        } = pending.completion.as_ref()?
        else {
            return None;
        };
        if picture_key != visible_picture_key {
            return None;
        }
        native_frames.for_current_authoring(snapshot, occurrence)
    }

    pub(crate) fn confirm_viewer_overlay_edit(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        binding: &super::preview_viewer_overlay::ViewerOverlayBinding,
        action_sequence: u64,
    ) {
        self.confirm_native_parameter_edit(
            snapshot,
            binding.occurrence,
            binding.frame,
            super::preview_viewer_overlay::OpenFxParameterCompletion::Viewer(action_sequence),
        );
    }

    pub(crate) fn confirm_native_parameter_edit(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        frame: super::preview_viewer_overlay::PresentedOpenFxFrame,
        completion: super::preview_viewer_overlay::OpenFxParameterCompletion,
    ) {
        self.viewer_edit_confirmation.set(
            super::preview_execution::NativeFrameAuthoring::from_snapshot(snapshot).map(
                |authoring| super::preview_viewer_overlay::ViewerEditConfirmation {
                    authoring,
                    worker: frame.worker(),
                    occurrence,
                    origin: frame.origin(),
                    completion,
                },
            ),
        );
    }

    fn viewer_edit_confirmation_for(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        worker: super::preview_viewer_overlay::ViewerOverlayWorker,
    ) -> Option<super::preview_viewer_overlay::ViewerEditConfirmation> {
        if snapshot.transport().is_speculative_preparation() {
            return None;
        }
        let confirmation = self.viewer_edit_confirmation.get()?;
        let authoring = super::preview_execution::NativeFrameAuthoring::from_snapshot(snapshot);
        if authoring != Some(confirmation.authoring) {
            self.viewer_edit_confirmation.set(None);
            return None;
        }
        (worker == confirmation.worker).then_some(confirmation)
    }

    pub(crate) fn submit_viewer_overlay_input(
        &self,
        binding: super::preview_viewer_overlay::ViewerOverlayBinding,
        input: crate::openfx_host::OverlayInput,
    ) -> Option<super::preview_viewer_overlay::ViewerOverlayInputReply> {
        use super::preview_viewer_overlay::ViewerOverlayWorker;
        let generation = self.execution.borrow().generation();
        match binding.frame.worker() {
            ViewerOverlayWorker::VisualExecution => {
                self.visual_execution.as_ref()?.submit_overlay_input(generation, binding, input)
            }
            ViewerOverlayWorker::CpuFallback => self
                .cpu_fallback_task
                .as_ref()?
                .submit_overlay_input(generation, binding, input),
        }
    }

    pub(crate) fn submit_private_state(
        &self,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        frame: super::preview_viewer_overlay::PresentedOpenFxFrame,
        deadline: Instant,
        button: Option<String>,
    ) -> Option<super::preview_viewer_overlay::PrivateStateReply> {
        use super::preview_viewer_overlay::ViewerOverlayWorker;
        let generation = self.execution.borrow().generation();
        match frame.worker() {
            ViewerOverlayWorker::VisualExecution => self
                .visual_execution
                .as_ref()?
                .submit_private_state(generation, occurrence, frame, deadline, button),
            ViewerOverlayWorker::CpuFallback => self
                .cpu_fallback_task
                .as_ref()?
                .submit_private_state(generation, occurrence, frame, deadline, button),
        }
    }

    pub(crate) fn submit_viewer_overlay_draw(
        &self,
        binding: super::preview_viewer_overlay::ViewerOverlayBinding,
    ) -> bool {
        use super::preview_viewer_overlay::ViewerOverlayWorker;
        let generation = self.execution.borrow().generation();
        match binding.frame.worker() {
            ViewerOverlayWorker::VisualExecution => self
                .visual_execution
                .as_ref()
                .is_some_and(|task| task.submit_overlay_draw(generation, binding)),
            ViewerOverlayWorker::CpuFallback => self
                .cpu_fallback_task
                .as_ref()
                .is_some_and(|task| task.submit_overlay_draw(generation, binding)),
        }
    }

    pub(crate) fn submit_parametric_background(
        &self,
        binding: super::preview_viewer_overlay::ParametricBackgroundBinding,
    ) -> Option<super::preview_viewer_overlay::ParametricBackgroundReply> {
        use super::preview_viewer_overlay::ViewerOverlayWorker;
        let generation = self.execution.borrow().generation();
        match binding.frame.worker() {
            ViewerOverlayWorker::VisualExecution => self
                .visual_execution
                .as_ref()?
                .submit_parametric_background(generation, binding),
            ViewerOverlayWorker::CpuFallback => self
                .cpu_fallback_task
                .as_ref()?
                .submit_parametric_background(generation, binding),
        }
    }

    pub(crate) fn cancel_viewer_overlay_draw(&self) {
        if let Some(task) = &self.visual_execution {
            task.cancel_overlay_draw();
        }
        if let Some(task) = &self.cpu_fallback_task {
            task.cancel_overlay_draw();
        }
    }

    /// A Draw can request a repaint of the accepted picture without scheduling
    /// another picture or forcing the Viewer to choose another presentation.
    pub(crate) fn has_viewer_overlay_draw(&self) -> bool {
        let generation = self.execution.borrow().generation();
        self.visual_execution
            .as_ref()
            .is_some_and(|task| task.has_overlay_draw(generation))
            || self
                .cpu_fallback_task
                .as_ref()
                .is_some_and(|task| task.has_overlay_draw(generation))
    }

    pub(crate) fn take_viewer_overlay_draw(
        &self,
        binding: &super::preview_viewer_overlay::ViewerOverlayBinding,
    ) -> Option<super::preview_viewer_overlay::OpenFxViewerDraw> {
        use super::preview_viewer_overlay::ViewerOverlayWorker;
        let generation = self.execution.borrow().generation();
        match binding.frame.worker() {
            ViewerOverlayWorker::VisualExecution => {
                self.visual_execution.as_ref()?.take_overlay_draw(generation, binding)
            }
            ViewerOverlayWorker::CpuFallback => {
                self.cpu_fallback_task.as_ref()?.take_overlay_draw(generation, binding)
            }
        }
    }

    /// Retain one ticketless immediate-successor GPU output for later promotion.
    ///
    /// This never changes the currently visible output. Generation rotation or
    /// a later successor replacement retires the slot automatically.
    pub(crate) fn register_prepared_gpu_successor(
        &self,
        playback_intent: crate::app::preview_execution::PreviewPlaybackIntent,
        output_key: PreviewOutputKey,
        output: O,
    ) {
        self.execution.borrow_mut().register_prepared_successor(
            playback_intent,
            output_key,
            output,
        );
        bump(&self.metrics.gpu_preview_external_frames_registered);
    }

    /// Whether ticketless work already proves this exact running coordinate.
    ///
    /// This is a bounded scheduling observation only. Presentation still
    /// requires a fresh current request carrying the active Frame Demand.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn has_prepared_successor_for_intent(
        &self,
        playback_intent: crate::app::preview_execution::PreviewPlaybackIntent,
    ) -> bool {
        self.execution.borrow().has_prepared_successor_for_intent(playback_intent)
    }

    pub(crate) fn prepared_successor_is_presentable(
        &self,
        intent: PreviewPlaybackIntent,
        matches_artifact: impl FnOnce(&PreviewOutputKey, &O) -> bool,
    ) -> bool {
        self.execution
            .borrow()
            .prepared_successor_is_presentable(intent, matches_artifact)
    }

    /// Whether the coordinator retains any physically usable GPU output,
    /// including a stale output that is not bound to the current intent.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn has_retained_gpu_output(&self) -> bool {
        self.execution.borrow().current_output().is_some()
    }

    /// Whether the sole registered output has this complete resolved identity.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn has_gpu_output_for_key(&self, key: &PreviewOutputKey) -> bool {
        self.execution
            .borrow()
            .current_output()
            .is_some_and(|(current, _)| current == key)
    }

    /// Complete identity of the sole physically retained GPU output.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn registered_gpu_output_key(&self) -> Option<PreviewOutputKey> {
        self.execution.borrow().current_output().map(|(key, _)| key.clone())
    }

    /// Cloneable semantic and Adapter artifact identity of the sole retained
    /// GPU output, irrespective of whether the active generation has already
    /// re-resolved it.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn registered_gpu_output_artifact(&self) -> Option<(PreviewOutputKey, O)> {
        self.execution
            .borrow()
            .current_output()
            .map(|(key, output)| (key.clone(), output.clone()))
    }

    /// Revalidate one retained output after the current resolved candidate
    /// proved the same complete semantic identity.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn revalidate_registered_gpu_output_for_key(&self, key: &PreviewOutputKey) -> bool {
        self.execution.borrow_mut().output_for(key).is_some()
    }

    /// Revoke a registered GPU output whose exact completion callback was lost.
    ///
    /// A force-retired quarantined submission may already have published
    /// queue-order; without its callback evidence the artifact must not stay
    /// current. Only the exact key is revoked; a newer output is untouched.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn clear_registered_output_for_key(&self, key: &PreviewOutputKey) {
        self.execution.borrow_mut().clear_current_output_for_key(key);
    }

    /// Revoke one prepared successor whose exact completion callback was lost.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn clear_prepared_successor_for_intent(&self, intent: PreviewPlaybackIntent) {
        self.execution.borrow_mut().clear_prepared_successor_for_intent(intent);
    }

    /// Complete identity of an already-published output proved under the
    /// active Preview generation.
    ///
    /// Unlike candidate resolution, this query cannot reactivate a stale
    /// output or schedule work. Presentation Adapters use it to observe a
    /// durable current artifact after its Frame Demand was already consumed.
    pub(crate) fn registered_exact_current_gpu_output_key(&self) -> Option<PreviewOutputKey> {
        self.execution.borrow().exact_current_output().map(|(key, _)| key.clone())
    }

    /// Clone the exact active-generation artifact for Adapter presentation.
    ///
    /// This read-only observation neither reactivates stale output nor consumes
    /// a frame demand. The Adapter must still validate its physical slot and
    /// publish through the existing Playback ticket seam.
    pub(crate) fn registered_exact_current_gpu_output_artifact(
        &self,
    ) -> Option<(PreviewOutputKey, O)> {
        self.execution
            .borrow()
            .exact_current_output()
            .map(|(key, output)| (key.clone(), output.clone()))
    }

    /// Prepared GPU output identity still relevant to the current transport
    /// coordinate.
    ///
    /// Before a frame boundary the prepared artifact belongs to the exact
    /// immediate successor. Immediately after that boundary it belongs to the
    /// exact current intent until promotion runs. Any other intent has been
    /// skipped or superseded and must not retain a physical presentation slot.
    pub(crate) fn registered_relevant_prepared_gpu_output_key(
        &self,
        current_intent: PreviewPlaybackIntent,
        immediate_successor_intent: Option<PreviewPlaybackIntent>,
    ) -> Option<PreviewOutputKey> {
        let execution = self.execution.borrow();
        execution
            .exact_prepared_successor_gpu_output_key_for_intent(current_intent)
            .or_else(|| {
                immediate_successor_intent.and_then(|intent| {
                    execution.exact_prepared_successor_gpu_output_key_for_intent(intent)
                })
            })
            .cloned()
    }

    /// Whether the retained output is the exact semantic and physical artifact.
    ///
    /// `matches_artifact` compares Adapter-owned physical identity (for
    /// example a Window texture key or a Headless resource key). Callers must
    /// not infer physical identity from the semantic [`PreviewOutputKey`]:
    /// multiple submissions may resolve the same semantic output.
    pub(crate) fn has_gpu_output_artifact(
        &self,
        key: &PreviewOutputKey,
        matches_artifact: impl Fn(&O) -> bool,
    ) -> bool {
        self.execution
            .borrow()
            .current_output()
            .is_some_and(|(current, output)| current == key && matches_artifact(output))
    }

    /// Resolve a Broker-owned heterogeneous candidate only after renderer
    /// completion evidence proves the exact GPU submission finished.
    pub(crate) fn finalize_heterogeneous_gpu_completion(
        &self,
        execution: PreviewGpuHeterogeneousExecution,
        completed: &mondrian_renderer::ViewerHeterogeneousGpuCompletedBatch,
        successor_preparation: bool,
    ) -> Result<PreviewVisualGpuCompletionDisposition, PreviewGpuHeterogeneousCompletionError> {
        let reusable = execution.reusable();
        if let Err(error) = execution.validate_completed(completed) {
            let disposition = self.fail_heterogeneous_gpu_execution(execution);
            self.queue_visual_terminal_disposition(disposition);
            return Err(error);
        }
        let lease = execution.into_lease()?;
        let active_generation = self.execution.borrow().generation();
        let active_epoch = self.transport_epoch.get();
        let lifecycle_current =
            lease.generation() == active_generation && active_epoch == Some(lease.epoch());
        let finalization = lease.finalize_gpu(lifecycle_current && reusable);
        if !lifecycle_current || !finalization.completion_recorded() {
            return Ok(PreviewVisualGpuCompletionDisposition::Release);
        }
        if finalization.deadline_status().is_missed() {
            return Ok(
                match (finalization.work_class(), finalization.demand_identity()) {
                    (mondrian_playback::FrameWorkClass::Playback, Some(identity)) => {
                        PreviewVisualGpuCompletionDisposition::TerminalCandidate(
                            mondrian_playback::FrameDeliveryCandidate::for_demand(
                                identity,
                                mondrian_playback::FrameDeliveryKind::Late,
                            ),
                        )
                    }
                    _ => PreviewVisualGpuCompletionDisposition::Release,
                },
            );
        }
        if successor_preparation && finalization.may_cache() {
            Ok(PreviewVisualGpuCompletionDisposition::PrepareSuccessor)
        } else if finalization.may_publish_current() {
            Ok(PreviewVisualGpuCompletionDisposition::PublishCurrent)
        } else {
            Ok(PreviewVisualGpuCompletionDisposition::Release)
        }
    }

    /// Fail one Broker-owned heterogeneous candidate before actual GPU
    /// completion. A latest exact Playback binding receives one timestamp-free
    /// `Failed` candidate; superseded or non-Playback work is released silently.
    pub(crate) fn fail_heterogeneous_gpu_execution(
        &self,
        execution: PreviewGpuHeterogeneousExecution,
    ) -> PreviewVisualGpuCompletionDisposition {
        execution
            .fail()
            .map_or(PreviewVisualGpuCompletionDisposition::Release, |failure| {
                self.visual_gpu_failure_disposition(failure)
            })
    }

    fn visual_gpu_failure_disposition(
        &self,
        failure: VisualExecutionGpuFailure,
    ) -> PreviewVisualGpuCompletionDisposition {
        let active_generation = self.execution.borrow().generation();
        let active_epoch = self.transport_epoch.get();
        if failure.generation() != active_generation || active_epoch != Some(failure.epoch()) {
            return PreviewVisualGpuCompletionDisposition::Release;
        }
        match (failure.work_class(), failure.demand_identity()) {
            (Some(mondrian_playback::FrameWorkClass::Playback), Some(identity)) => {
                PreviewVisualGpuCompletionDisposition::TerminalCandidate(
                    mondrian_playback::FrameDeliveryCandidate::for_demand(
                        identity,
                        mondrian_playback::FrameDeliveryKind::Failed,
                    ),
                )
            }
            _ => PreviewVisualGpuCompletionDisposition::Release,
        }
    }

    fn queue_visual_terminal_disposition(
        &self,
        disposition: PreviewVisualGpuCompletionDisposition,
    ) {
        if let PreviewVisualGpuCompletionDisposition::TerminalCandidate(candidate) = disposition {
            self.queue_visual_terminal_candidate(candidate);
        }
    }

    fn queue_visual_terminal_candidate(
        &self,
        candidate: mondrian_playback::FrameDeliveryCandidate,
    ) -> bool {
        let mut candidates = self.visual_terminal_candidates.borrow_mut();
        if candidates.iter().any(|existing| existing.identity() == candidate.identity()) {
            return false;
        }
        candidates.push(candidate);
        true
    }

    /// A ticketless result belongs to an exact Preview intent. Reject an
    /// expired current demand before moving its pixels into that demand's
    /// candidate. The original pending slot remains its sole owner.
    fn defer_expired_cpu_preparation(
        &self,
        attempt: &super::preview_cpu_fallback_task::PreviewCpuFallbackAttempt,
        transport: PreviewTransportSnapshot,
        now: Instant,
    ) -> bool {
        attempt.speculative && self.report_expired_cpu_demand(transport, now)
    }

    fn report_expired_cpu_demand(&self, transport: PreviewTransportSnapshot, now: Instant) -> bool {
        if let Some(demand) = transport.demand()
            && demand.adapter_deadline().is_some_and(|deadline| now > deadline)
        {
            if self.queue_visual_terminal_candidate(
                mondrian_playback::FrameDeliveryCandidate::for_demand(
                    demand.identity(),
                    mondrian_playback::FrameDeliveryKind::Late,
                ),
            ) {
                self.work_notifier.result_became_pollable();
            }
            return true;
        }
        false
    }

    fn retire_processor_feedback_view(&self) {
        self.pending_visual_progress_end.set(None);
        self.editor_refresh_scale.set(None);
        if let Some(presentation) = self.pending_native_visual_question.borrow_mut().take() {
            presentation.dismiss();
        }
        let Some(epoch) = self.transport_epoch.get() else {
            self.current_processor_feedback_scope.set(None);
            self.pending_processor_feedback.borrow_mut().take();
            self.completed_preparation_feedback.borrow_mut().take();
            return;
        };
        let generation = self.execution.borrow().generation();
        self.completed_preparation_feedback
            .borrow_mut()
            .take_if(|update| update.scope.generation != generation || update.scope.epoch != epoch);
        let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope {
            key: None,
            generation,
            epoch,
        };
        self.current_processor_feedback_scope.set(Some(scope));
        *self.pending_processor_feedback.borrow_mut() = Some(
            super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                scope,
                feedback: mondrian_effects::EffectProcessorFeedbackBatch::new(),
            },
        );
    }

    fn bind_current_processor_feedback_scope(
        &self,
        scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
    ) {
        if self.current_processor_feedback_scope.get() != Some(scope) {
            self.pending_visual_progress_end.set(None);
            self.editor_refresh_scale.set(None);
            self.current_processor_feedback_scope.set(Some(scope));
            *self.pending_processor_feedback.borrow_mut() = Some(
                super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                    scope,
                    feedback: mondrian_effects::EffectProcessorFeedbackBatch::new(),
                },
            );
        }
    }

    /// Drain the bounded visual worker handoff without blocking the caller.
    ///
    /// Ready CPU prefixes remain move-only and bounded by the Broker/result
    /// capacities. Failed attempts retain only a bounded diagnostic string and
    /// an optional exact terminal Playback candidate.
    fn pump_visual_execution_results(
        &self,
        pending_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) -> PreviewWorkPoll {
        let Some(task) = self.visual_execution.as_ref() else {
            return PreviewWorkPoll::default();
        };
        self.visual_ready
            .borrow_mut()
            .retain(|_, ready| ready.preparation_owner_is_active());
        self.visual_failures.borrow_mut().retain(|_, failure| {
            failure.preparation_owner_is_active() && !failure.retry_is_ready()
        });
        let active_generation = self.execution.borrow().generation();
        let active_epoch = self.transport_epoch.get();
        let mut outcome = PreviewWorkPoll::default();
        let mut drained = 0usize;
        for _ in 0..MEDIA_PREVIEW_MAX_COMPLETED_RESULTS_PER_POLL {
            let result = match task.try_poll() {
                VisualExecutionTaskPoll::Result(result) => *result,
                VisualExecutionTaskPoll::Empty => break,
                VisualExecutionTaskPoll::Disconnected => {
                    outcome.visible_change |=
                        self.observe_visual_execution_disconnect(pending_demand);
                    break;
                }
            };
            drained = drained.saturating_add(1);
            match result {
                VisualExecutionTaskResult::SourceRequest(request) => {
                    self.observe_processor_source_request(*request);
                    outcome.needs_follow_up_poll = true;
                }
                VisualExecutionTaskResult::NativeGuiAction(action) => {
                    // This is an idle bank-owned action, with no current frame
                    // generation or fabricated completion scope. Main App
                    // independently verifies current author and actual owner.
                    let _ = self.pending_native_visual_actions.borrow_mut().push(action);
                }
                VisualExecutionTaskResult::NativeQuestion(presentation) => {
                    self.observe_native_visual_question(
                        presentation,
                        active_generation,
                        active_epoch,
                    );
                }
                VisualExecutionTaskResult::PrefixReady(ready) => {
                    let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope {
                        key: Some(
                            super::preview_processor_feedback::PreviewProcessorWorkKey::Visual(
                                ready.key(),
                            ),
                        ),
                        generation: ready.generation(),
                        epoch: ready.epoch(),
                    };
                    self.record_visual_progress_end(scope);
                    if ready.generation() == active_generation
                        && active_epoch == Some(ready.epoch())
                        && ready.preparation_owner_is_active()
                    {
                        self.visual_failures.borrow_mut().remove(&ready.key());
                        self.visual_ready.borrow_mut().insert(ready.key(), ready);
                        outcome.visible_change = true;
                    }
                    // A stale result drops here and its lease removes the
                    // unresolved Broker binding through RAII.
                }
                VisualExecutionTaskResult::Failed(failed) => {
                    if !failed.preparation_owner_is_active() {
                        continue;
                    }
                    let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope {
                        key: Some(
                            super::preview_processor_feedback::PreviewProcessorWorkKey::Visual(
                                failed.key(),
                            ),
                        ),
                        generation: failed.generation(),
                        epoch: failed.epoch(),
                    };
                    self.record_visual_progress_end(scope);
                    self.finish_editor_refresh(scope);
                    self.observe_visual_execution_failure(&failed, active_generation, active_epoch);
                    outcome.visible_change |= failed.generation() == active_generation
                        && active_epoch == Some(failed.epoch());
                }
            }
        }
        // Reaching the exact bound cannot prove the channel is empty. Request
        // one more bounded turn even when every result was published before
        // the native event sampled its final work-watch revision.
        outcome.needs_follow_up_poll |= visual_execution_drain_needs_follow_up(drained);
        outcome
    }

    fn record_visual_progress_end(
        &self,
        scope: super::preview_processor_feedback::PreviewProcessorFeedbackScope,
    ) {
        if self.current_processor_feedback_scope.get() == Some(scope) {
            self.pending_visual_progress_end.set(Some(scope));
        }
    }

    fn take_visual_processor_progress(
        &self,
    ) -> Option<super::preview_processor_feedback::PreviewProcessorProgressUpdate> {
        let latest = self.visual_execution.as_ref().and_then(|task| task.take_progress());
        let current = self.current_processor_feedback_scope.get()?;
        if current.generation != self.execution.borrow().generation()
            || Some(current.epoch) != self.transport_epoch.get()
        {
            return None;
        }
        if self.pending_visual_progress_end.take() == Some(current) {
            // A worker publishes all its progress before posting completion.
            // Sampling once after draining results prevents stale resurrection.
            return Some(
                super::preview_processor_feedback::PreviewProcessorProgressUpdate {
                    scope: current,
                    receipt: None,
                },
            );
        }
        latest.filter(|update| update.scope == current)
    }

    fn processor_source_scope_is_active(
        &self,
        request: &super::preview_processor_sources::PreviewProcessorSourceRequest,
    ) -> bool {
        let scope = request.scope();
        // A live execution owns its Source reply independently of the current
        // UI feedback view. Another same-generation candidate may replace that
        // view while this serial worker is still waiting for admitted pixels.
        // Generation/epoch retirement and the worker's wait owner remain the
        // execution authority; output and feedback publication have their own
        // stricter attempt checks.
        request.is_active()
            && scope.generation == self.execution.borrow().generation()
            && self.transport_epoch.get() == Some(scope.epoch)
    }

    fn observe_processor_source_request(
        &self,
        request: super::preview_processor_sources::PreviewProcessorSourceRequest,
    ) {
        if !self.processor_source_scope_is_active(&request) {
            return;
        }
        let mut pending = self.pending_processor_sources.borrow_mut();
        pending.retain(|request| self.processor_source_scope_is_active(request));
        // Each of the two existing serial CPU domains can have one live wait.
        if pending.len() < 2 {
            pending.push(request);
        }
    }

    /// Request machine-local title catalog discovery without affecting frame identity.
    pub(crate) fn request_title_font_catalog(&self) {
        self.title_task.borrow_mut().request_font_catalog();
    }

    pub(crate) fn title_font_catalog(&self) -> super::preview_title_task::TitleFontCatalogState {
        self.title_task.borrow().font_catalog().clone()
    }

    fn pump_processor_source_requests(&self) -> PreviewWorkPoll {
        let mut outcome = PreviewWorkPoll::default();
        // Observe title completion before servicing dependent source waits.
        // A background lookup cannot consume a current candidate's retry pulse.
        let title_poll = self.title_task.borrow_mut().poll_finished();
        outcome.candidate_retry_required |=
            title_poll.candidate_retry_required(self.execution.borrow().is_pending());
        outcome.needs_follow_up_poll |= title_poll.needs_follow_up_poll;
        // Admission can observe a producer failure and retire the generation.
        // Never keep a queue borrow across that production callback.
        let pending = std::mem::take(&mut *self.pending_processor_sources.borrow_mut());
        for mut request in pending {
            if !self.processor_source_scope_is_active(&request) {
                continue;
            }
            let done = request.poll_with_store(
                &self.frame_store,
                |key, policy| self.media_frame_for_frozen_key(key.clone(), policy, true),
                |request| {
                    self.title_task
                        .borrow_mut()
                        .resolve_polled(std::borrow::Cow::Borrowed(request))
                        .into()
                },
                |request| {
                    self.title_task
                        .borrow_mut()
                        .resolve_metadata_polled(std::borrow::Cow::Borrowed(request))
                },
            );
            if !done && self.processor_source_scope_is_active(&request) {
                outcome.needs_follow_up_poll |= request.needs_admission_retry();
                let mut queue = self.pending_processor_sources.borrow_mut();
                if queue.len() < 2 {
                    queue.push(request);
                }
            }
        }
        outcome
    }

    fn observe_cpu_fallback_stopped(
        &self,
        stopped: Box<super::preview_cpu_fallback_task::PreviewCpuFallbackStopped>,
        now: Instant,
    ) -> PreviewWorkPoll {
        let mut outcome = PreviewWorkPoll::default();
        let is_current = stopped.generation == self.execution.borrow().generation()
            && self.transport_epoch.get() == Some(stopped.epoch)
            && self.cpu_fallback_in_flight.borrow().as_ref().is_some_and(|pending| {
                stopped.attempt.as_ref() == Some(&pending.attempt)
                    && pending.attempt.generation == stopped.generation
                    && pending.attempt.epoch == stopped.epoch
                    && pending.attempt.output_key == stopped.output_key
            });
        if !is_current {
            // A retired attempt can free the worker's bounded request slot
            // after admission of a newer candidate encountered backpressure.
            // Only request a fresh evaluation. This receipt has no authority
            // to consume the current demand or displace a scheduled attempt.
            outcome.candidate_retry_required = self.cpu_fallback_in_flight.borrow().is_none()
                && self.execution.borrow().is_pending();
            return outcome;
        }
        // The first successor can exhaust preroll before a second
        // picture finishes. Its elapsed time is a lower bound on cost.
        // It cannot confer readiness or grant a replacement ticket.
        if stopped.reason == mondrian_effects::EffectProcessorStopReason::DeadlineExpired
            && let Some(attempt) = stopped.attempt.as_ref()
            && attempt.speculative
            && self.awaiting_first_cpu_successor(attempt)
        {
            self.observe_cpu_playback_cost(attempt, app_duration_us(stopped.elapsed));
        }
        // The worker has already released its inputs and working grant. An
        // admission stop cannot consume Late before presentation grace ends.
        if stopped.reason == mondrian_effects::EffectProcessorStopReason::DeadlineExpired
            && stopped.delivery_deadline.is_some_and(|end| now <= end)
        {
            // A demand with grace already has a Playback wake. Asking for an
            // immediate follow-up here would spin the UI until that wake.
            self.cpu_fallback_in_flight.borrow_mut().as_mut().unwrap().deferred_stop =
                Some(stopped);
            return outcome;
        }
        let pending = self.cpu_fallback_in_flight.borrow_mut().take().unwrap();
        let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
            &stopped.output_key,
            stopped.generation,
            stopped.epoch,
        );
        if self.current_processor_feedback_scope.get() == Some(scope) {
            self.finish_editor_refresh(scope);
            outcome.processor_progress = Some(
                super::preview_processor_feedback::PreviewProcessorProgressUpdate {
                    scope,
                    receipt: None,
                },
            );
        }
        if stopped.reason == mondrian_effects::EffectProcessorStopReason::DeadlineExpired
            && let Some(identity) = stopped.demand_identity
            && identity.epoch == pending.attempt.intent.epoch
            && identity.quality_revision == pending.attempt.intent.quality_revision
            && identity.target_frame == pending.attempt.intent.frame
        {
            self.observe_cpu_demand_expiry(&pending.attempt, app_duration_us(stopped.elapsed));
            outcome.frame_delivery_candidates.push(
                mondrian_playback::FrameDeliveryCandidate::for_demand(
                    identity,
                    mondrian_playback::FrameDeliveryKind::Late,
                ),
            );
        }
        // A cooperative stop is not a persistent semantic failure. Playback
        // alone decides whether this exact original demand can consume Late.
        self.execution.borrow_mut().set_pending(false);
        outcome.visible_change = true;
        outcome
    }

    fn poll_deferred_cpu_stop(&self, now: impl FnOnce() -> Instant) -> Option<PreviewWorkPoll> {
        let receipt = self.cpu_fallback_in_flight.borrow_mut().as_mut()?.deferred_stop.take()?;
        Some(self.observe_cpu_fallback_stopped(receipt, now()))
    }

    fn pump_cpu_fallback_results(&self) -> PreviewWorkPoll {
        let Some(task) = self.cpu_fallback_task.as_ref() else {
            return PreviewWorkPoll::default();
        };
        let active_generation = self.execution.borrow().generation();
        let active_epoch = self.transport_epoch.get();
        let processor_progress = task.take_progress().filter(|update| {
            self.current_processor_feedback_scope.get() == Some(update.scope)
                && update.scope.generation == active_generation
                && active_epoch == Some(update.scope.epoch)
                && self.cpu_fallback_in_flight.borrow().as_ref().is_some_and(|pending| {
                    super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
                        &pending.attempt.output_key,
                        pending.attempt.generation,
                        pending.attempt.epoch,
                    ) == update.scope
                })
        });
        let mut outcome = PreviewWorkPoll { processor_progress, ..Default::default() };
        if let Some(terminal) = self.poll_deferred_cpu_stop(Instant::now) {
            outcome.merge(terminal);
        }
        while let Some(result) = task.try_poll() {
            match result {
                PreviewCpuFallbackResult::SourceRequest(request) => {
                    self.observe_processor_source_request(*request);
                    outcome.needs_follow_up_poll = true;
                }
                PreviewCpuFallbackResult::NativeGuiAction(action) => {
                    // This is an idle bank-owned action, with no current frame
                    // generation or fabricated completion scope. Main App
                    // independently verifies current author and actual owner.
                    let _ = self.pending_native_visual_actions.borrow_mut().push(*action);
                }
                PreviewCpuFallbackResult::NativeQuestion(presentation) => {
                    self.observe_native_visual_question(
                        presentation,
                        active_generation,
                        active_epoch,
                    );
                }
                PreviewCpuFallbackResult::Ready(mut ready) => {
                    let scope =
                        super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
                            &ready.output_key,
                            ready.generation,
                            ready.epoch,
                        );
                    let is_current = ready.generation == active_generation
                        && active_epoch == Some(ready.epoch)
                        && self.cpu_fallback_in_flight.borrow().as_ref().is_some_and(|pending| {
                            ready.attempt.as_ref() == Some(&pending.attempt)
                                && pending.attempt.generation == ready.generation
                                && pending.attempt.epoch == ready.epoch
                                && pending.attempt.output_key == ready.output_key
                        });
                    if is_current && self.current_processor_feedback_scope.get() == Some(scope) {
                        self.complete_editor_refresh(scope);
                        outcome.processor_progress = Some(
                            super::preview_processor_feedback::PreviewProcessorProgressUpdate {
                                scope,
                                receipt: None,
                            },
                        );
                    }
                    if is_current {
                        if let Some(frame) = ready.render_cache_frame.take() {
                            self.timeline_render_cache.borrow_mut().publish(frame);
                        }
                        self.cpu_fallback_failure.borrow_mut().take();
                        let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(&ready.output_key, ready.generation, ready.epoch);
                        if self.current_processor_feedback_scope.get() == Some(scope) {
                            *self.pending_processor_feedback.borrow_mut() = Some(
                                super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                                    scope,
                                    feedback: std::mem::take(
                                        &mut ready.execution.processor_feedback,
                                    ),
                                },
                            );
                        }
                        self.record_composite(ready.execution.composite_diagnostics);
                        for diagnostics in &ready.execution.input_color_diagnostics {
                            self.record_color_transform(*diagnostics);
                        }
                        if ready.execution.input_color_stage_diagnostics
                            != RenderColorStageDiagnostics::default()
                        {
                            self.record_color_stage(ready.execution.input_color_stage_diagnostics);
                        }
                        if ready.execution.composite_diagnostics.legacy_rgba8_composites > 0 {
                            self.record_preview_gpu_output_blocker(
                                &PreviewGpuOutputBlocker::LegacyRgba8CompositeBoundary {
                                    legacy_composites: ready
                                        .execution
                                        .composite_diagnostics
                                        .legacy_rgba8_composites,
                                },
                            );
                        }
                        if let Some(diagnostics) = ready.execution.color_diagnostics {
                            self.record_color_transform(diagnostics);
                        }
                        if let Some(diagnostics) = ready.execution.monitor_color_diagnostics {
                            self.record_color_transform(diagnostics);
                        }
                        self.record_color_stage(ready.execution.color_stage_diagnostics);
                        let mut stage_durations = PreviewRenderStageDurations::default();
                        stage_durations
                            .accumulate_cpu_execution(ready.execution.execution_durations);
                        let total_duration_us = ready
                            .execution
                            .execution_durations
                            .working_prepare_us
                            .saturating_add(ready.execution.execution_durations.cpu_composite_us)
                            .saturating_add(
                                ready.execution.execution_durations.cpu_output_boundary_us,
                            );
                        if let Some(attempt) = &ready.attempt {
                            self.observe_cpu_playback_cost(attempt, total_duration_us);
                        }
                        self.record_render_stage_durations(total_duration_us, stage_durations);
                        let admitted = match ready.frame {
                            super::preview_frame_store::PreviewViewerCpuFrame::Raster(frame) => {
                                let native_frames = ready
                                    .execution
                                    .native_frames
                                    .take()
                                    .map(|origins| (frame.resource_key.clone(), origins));
                                let admitted = self
                                    .frame_store
                                    .borrow_mut()
                                    .insert_viewer_frame(ready.output_key.clone(), frame);
                                if admitted {
                                    let mut pending = self.cpu_fallback_in_flight.borrow_mut();
                                    if let Some(attempt) = pending.as_mut()
                                        && attempt.attempt.candidate_id.is_some()
                                    {
                                        attempt.completion =
                                            Some(PreviewCpuFallbackCompletion::Raster {
                                                native_frames,
                                            });
                                    } else {
                                        pending.take();
                                    }
                                }
                                admitted
                            }
                            super::preview_frame_store::PreviewViewerCpuFrame::Working(frame) => {
                                match ready.working_resource.take() {
                                    Some(resource) => {
                                        let admitted = self
                                            .frame_store
                                            .borrow_mut()
                                            .insert_admitted_working_frame(
                                                ready.output_key.clone(),
                                                frame,
                                                resource.clone(),
                                            );
                                        if admitted
                                            && let Some(pending) =
                                                self.cpu_fallback_in_flight.borrow_mut().as_mut()
                                        {
                                            pending.completion =
                                                Some(PreviewCpuFallbackCompletion::WorkingGpu {
                                                    _resource: resource,
                                                    native_frames: ready
                                                        .execution
                                                        .native_frames
                                                        .take(),
                                                });
                                        }
                                        admitted
                                    }
                                    None => false,
                                }
                            }
                        };
                        if !admitted {
                            let semantic_key = self
                                .cpu_fallback_in_flight
                                .borrow_mut()
                                .take()
                                .map_or(ready.output_key, |pending| pending.attempt.semantic_key);
                            self.cpu_fallback_failure.borrow_mut().replace((
                                semantic_key,
                                VisualExecutionFailureView {
                                    detail: "Viewer CPU result exceeds its residency grant"
                                        .to_owned(),
                                    blocked: None,
                                    native_wait: None,
                                    terminal: Some(PreviewUnavailability::blocked(
                                        PreviewOutputStage::FramePackaging,
                                        "Viewer CPU result exceeds its residency grant",
                                    )),
                                    preparation_interest: None,
                                },
                            ));
                        }
                        self.execution.borrow_mut().set_pending(false);
                        outcome.visible_change = true;
                    }
                }
                PreviewCpuFallbackResult::Stopped(stopped) => {
                    outcome.merge(self.observe_cpu_fallback_stopped(stopped, Instant::now()));
                }
                PreviewCpuFallbackResult::Failed(failed) => {
                    let scope =
                        super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
                            &failed.output_key,
                            failed.generation,
                            failed.epoch,
                        );
                    let is_current = failed.generation == active_generation
                        && active_epoch == Some(failed.epoch)
                        && self.cpu_fallback_in_flight.borrow().as_ref().is_some_and(|pending| {
                            failed.attempt.as_ref() == Some(&pending.attempt)
                                && pending.attempt.generation == failed.generation
                                && pending.attempt.epoch == failed.epoch
                                && pending.attempt.output_key == failed.output_key
                        });
                    if is_current && self.current_processor_feedback_scope.get() == Some(scope) {
                        self.finish_editor_refresh(scope);
                        outcome.processor_progress = Some(
                            super::preview_processor_feedback::PreviewProcessorProgressUpdate {
                                scope,
                                receipt: None,
                            },
                        );
                    }
                    if is_current {
                        let semantic_key = self
                            .cpu_fallback_in_flight
                            .borrow_mut()
                            .take()
                            .map_or(failed.output_key.clone(), |pending| {
                                pending.attempt.semantic_key
                            });
                        self.cpu_fallback_failure.borrow_mut().replace((
                            semantic_key,
                            VisualExecutionFailureView {
                                detail: failed.reason,
                                blocked: failed.blocked.clone(),
                                native_wait: self
                                    .subscribe_to_instance_release(failed.exclusive_instance_wait),
                                terminal: Some(failed.unavailability),
                                preparation_interest: None,
                            },
                        ));
                        let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(&failed.output_key, failed.generation, failed.epoch);
                        if self.current_processor_feedback_scope.get() == Some(scope)
                            && let Some(receipt) = failed.blocked
                        {
                            let mut feedback =
                                mondrian_effects::EffectProcessorFeedbackBatch::new();
                            if feedback.push((*receipt).clone()).is_ok() {
                                *self.pending_processor_feedback.borrow_mut() = Some(super::preview_processor_feedback::PreviewProcessorFeedbackUpdate { scope, feedback });
                            }
                        }
                        self.execution.borrow_mut().set_pending(false);
                        outcome.visible_change = true;
                    }
                }
            }
        }
        outcome
    }

    pub(crate) fn request_preview_cache_clear(&self) {
        self.timeline_render_cache.borrow_mut().request_clear();
    }

    pub(crate) fn preview_cache_status(
        &self,
    ) -> super::preview_render_cache::PreviewCacheRuntimeStatus {
        self.timeline_render_cache.borrow().status()
    }

    fn pump_timeline_render_cache_results(&self) -> PreviewWorkPoll {
        PreviewWorkPoll {
            visible_change: self.timeline_render_cache.borrow_mut().pump(),
            ..PreviewWorkPoll::default()
        }
    }

    fn observe_visual_execution_disconnect(
        &self,
        pending_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) -> bool {
        if !worker_disconnect_is_terminal_health_failure(
            usize::from(self.visual_execution.is_some()),
            self.shutdown.is_requested(),
            self.visual_execution_health_failed.get(),
        ) {
            return false;
        }
        self.visual_execution_health_failed.set(true);
        if let Some(task) = self.visual_execution.as_ref() {
            task.close_after_worker_disconnect();
        }
        self.visual_ready.borrow_mut().clear();
        self.visual_failures.borrow_mut().clear();
        self.retire_processor_feedback_view();
        self.execution.borrow_mut().set_pending(false);
        if let Some(identity) = pending_demand {
            self.queue_visual_terminal_candidate(
                mondrian_playback::FrameDeliveryCandidate::for_demand(
                    identity,
                    mondrian_playback::FrameDeliveryKind::Failed,
                ),
            );
        }
        tracing::error!(
            "Preview visual execution result channel disconnected; visual admission is terminally unavailable"
        );
        true
    }

    /// Publish the one terminal media-worker health transition.
    ///
    /// Workerless test/runtime configurations and intentional shutdown are not
    /// failures. A production receiver disconnect means every configured
    /// result producer has exited, so no queued decode may remain authoritative.
    pub(crate) fn observe_media_worker_result_disconnect(&self) -> bool {
        if !worker_disconnect_is_terminal_health_failure(
            self.decode_worker_count,
            self.shutdown.is_requested(),
            self.media_worker_health_failed.get(),
        ) {
            return false;
        }
        self.media_worker_health_failed.set(true);
        self.scheduler.close();
        self.execution.borrow_mut().set_pending(false);
        tracing::error!(
            decode_worker_count = self.decode_worker_count,
            "Preview media result channel disconnected before shutdown; decode admission is terminally unavailable"
        );
        true
    }

    /// Whether the configured media worker group terminated unexpectedly.
    pub(crate) fn media_worker_health_failed(&self) -> bool {
        self.media_worker_health_failed.get()
    }

    fn observe_visual_execution_failure(
        &self,
        failed: &VisualExecutionFailed,
        active_generation: u64,
        active_epoch: Option<mondrian_playback::PlaybackEpoch>,
    ) {
        if !failed.preparation_owner_is_active() {
            return;
        }
        if failed.owns_terminal_binding()
            && (failed.terminal_evidence().is_some()
                || failed.failure().processor_blocked().is_some()
                || failed.failure().exclusive_instance_wait().is_some())
            && failed.generation() == active_generation
            && active_epoch == Some(failed.epoch())
        {
            self.visual_failures.borrow_mut().insert(
                failed.key(),
                VisualExecutionFailureView {
                    detail: failed.failure().to_string(),
                    blocked: failed.failure().processor_blocked().map(std::sync::Arc::clone),
                    native_wait: self
                        .subscribe_to_instance_release(failed.failure().exclusive_instance_wait()),
                    terminal: failed.failure().unavailability(),
                    preparation_interest: failed.preparation_interest().cloned(),
                },
            );
        }
        let Some(identity) = failed.demand_identity() else {
            return;
        };
        let kind = if failed.failure().processor_blocked().is_some()
            || failed.failure().exclusive_instance_wait().is_some()
            || failed.failure().unavailability().is_some_and(|reason| {
                reason.disposition()
                    == super::preview_unavailability::PreviewUnavailabilityDisposition::Blocked
            }) {
            Some(mondrian_playback::FrameDeliveryKind::Blocked)
        } else {
            match failed.failure() {
                VisualExecutionTaskFailure::BrokerCanceled {
                    evidence:
                        mondrian_playback::FrameExecutionCancellationEvidence {
                            cancellation:
                                mondrian_playback::FrameExecutionCancellation::DeadlineExpired {
                                    ..
                                },
                            ..
                        },
                } => Some(mondrian_playback::FrameDeliveryKind::Late),
                VisualExecutionTaskFailure::BrokerCanceled { .. } => None,
                VisualExecutionTaskFailure::LeaseUnavailable
                | VisualExecutionTaskFailure::PreparedTimeline { .. }
                | VisualExecutionTaskFailure::RendererBatch(_)
                | VisualExecutionTaskFailure::WorkerPanicked { .. } => {
                    Some(mondrian_playback::FrameDeliveryKind::Failed)
                }
            }
        };
        let Some(kind) = kind else {
            return;
        };
        self.queue_visual_terminal_candidate(
            mondrian_playback::FrameDeliveryCandidate::for_demand(identity, kind),
        );
    }

    fn subscribe_to_instance_release(
        &self,
        origin: Option<mondrian_core::EffectProcessorOwnerId>,
    ) -> Option<Arc<crate::openfx_host::OpenFxInstanceWait>> {
        origin.map(|origin| {
            crate::openfx_host::OpenFxInstanceWait::subscribe(
                origin,
                std::task::Waker::from(Arc::new(self.work_notifier.clone())),
            )
        })
    }

    fn take_visual_terminal_candidates(
        &self,
        pending_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) -> Vec<mondrian_playback::FrameDeliveryCandidate> {
        let candidates = self.visual_terminal_candidates.take();
        pending_demand
            .and_then(|pending| {
                candidates.into_iter().find(|candidate| candidate.identity() == pending)
            })
            .into_iter()
            .collect()
    }

    /// Record rejection by a concrete presentation Adapter before publication.
    pub(crate) fn reject_gpu_output_registration(&self) {
        bump(&self.metrics.gpu_preview_external_frames_rejected);
    }

    /// Clear any external GPU viewer frame currently advertised by the service.
    pub(crate) fn clear_external_viewer_frame(&self) {
        self.execution.borrow_mut().clear_output();
        bump(&self.metrics.gpu_preview_external_frames_cleared);
    }

    /// Clear a quarantined output only if it is still the exact semantic and
    /// physical artifact registered by its Adapter.
    ///
    /// A late callback may share [`PreviewOutputKey`] with a newer submission.
    /// The Adapter-supplied predicate therefore remains part of the authority
    /// check and must compare a unique physical publication identity.
    pub(crate) fn clear_external_viewer_frame_for_artifact(
        &self,
        key: &PreviewOutputKey,
        matches_artifact: impl Fn(&O) -> bool,
    ) -> bool {
        let cleared = self.execution.borrow_mut().clear_output_if(key, matches_artifact);
        if cleared {
            bump(&self.metrics.gpu_preview_external_frames_cleared);
        }
        cleared
    }

    /// Synchronize the display output contract snapshot used by preview scheduling.
    pub(crate) fn set_display_output_snapshot(&self, snapshot: Option<&DisplayOutputSnapshot>) {
        let previous_identity = self.display_snapshot_identity.get();
        let next_identity = snapshot.map(DisplayOutputSnapshot::contract_identity);

        if previous_identity != next_identity {
            self.invalidate_viewer_frames();
        }

        self.display_snapshot.replace(snapshot.cloned());
        self.display_snapshot_identity.set(next_identity);
    }

    pub(crate) fn set_effect_frontier_device(
        &self,
        device: Option<mondrian_renderer::NativeEffectFrontier>,
    ) {
        if self.effect_frontier_device.replace(device.clone()) != device {
            self.invalidate_viewer_frames();
        }
    }

    pub(crate) fn invalidate_viewer_frames(&self) {
        self.frame_store.borrow_mut().clear_viewer_frames();
        self.execution.borrow_mut().clear_output();
        self.invalidate_preview_generation();
        self.scheduler.prune_obsolete();
    }

    fn apply_visual_dependency_refreshes(
        &self,
    ) -> std::result::Result<bool, PreviewUnavailability> {
        self.ensure_visual_dependency_observer_healthy()?;
        let refreshes = self.visual_dependencies.poll_refreshes();
        self.ensure_visual_dependency_observer_healthy()?;
        if refreshes.is_empty() {
            return Ok(false);
        }
        {
            let mut programs = self.visual_programs.borrow_mut();
            for refresh in &refreshes {
                programs.invalidate_sequence(refresh.sequence_id);
                tracing::info!(
                    sequence_id = %refresh.sequence_id,
                    sequence_revision = ?refresh.sequence_revision,
                    effect_registry_revision = refresh.effect_registry_revision,
                    reason = %refresh.reason,
                    "evicted stale Preview visual program"
                );
            }
        }
        // A nested Sequence may contribute to any retained root Viewer frame.
        // Clear only the derived Viewer product; decoded-media residency has a
        // separate physical identity and remains valid.
        self.frame_store.borrow_mut().clear_viewer_frames();
        self.execution.borrow_mut().clear_output();
        self.invalidate_preview_generation();
        self.scheduler.prune_obsolete();
        Ok(true)
    }

    fn ensure_visual_dependency_observer_healthy(
        &self,
    ) -> std::result::Result<(), PreviewUnavailability> {
        if !self.visual_dependencies.is_healthy() {
            if !self.visual_dependency_health_failed.replace(true) {
                self.visual_programs.borrow_mut().clear();
                self.frame_store.borrow_mut().clear_viewer_frames();
                self.execution.borrow_mut().clear_output();
                self.invalidate_preview_generation();
                self.scheduler.prune_obsolete();
            }
            return Err(PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                "Preview visual dependency observer is unavailable",
            ));
        }
        self.visual_dependency_health_failed.set(false);
        Ok(())
    }

    fn activate_preview_generation(
        &self,
        key: ViewerPreviewGenerationKey,
    ) -> PreviewGenerationBinding {
        // A stopped transport may retain decoded hardware surfaces until its
        // final Viewer output is independently usable. Registration can race
        // the worker lease's final Broker resolution, so retry at the last
        // safe boundary before changing the generation proof. Rotating first
        // would make the retained output stale and permanently miss this
        // release window, allowing decoder surface pools to accumulate across
        // exact seeks.
        let will_rotate = !self.execution.borrow().is_current_generation_key(&key);
        if will_rotate {
            tracing::trace!(
                previous = ?self.execution.borrow().current_generation_key(),
                next = ?key,
                "Preview generation contract changed"
            );
            self.try_release_settled_transport_media_residency();
        }
        let generation_transition = self
            .execution
            .borrow()
            .current_generation_key()
            .map_or(ViewerPreviewGenerationTransition::Semantic, |current| {
                key.transition_from(current)
            });
        let binding =
            self.execution
                .borrow_mut()
                .bind_generation(key, || match generation_transition {
                    ViewerPreviewGenerationTransition::ViewerOnly => {
                        self.scheduler.begin_generation_preserving_playback_locality()
                    }
                    ViewerPreviewGenerationTransition::Representation => {
                        self.scheduler.begin_generation_preserving_in_flight_playback_locality()
                    }
                    ViewerPreviewGenerationTransition::Semantic => {
                        self.scheduler.begin_generation()
                    }
                });
        let generation = match binding {
            PreviewGenerationBinding::Current(generation)
            | PreviewGenerationBinding::Rotated(generation) => generation,
        };
        if matches!(binding, PreviewGenerationBinding::Rotated(_)) {
            self.current_auxiliary_advisory.borrow_mut().take();
            self.retire_cpu_fallback_pending();
            self.cpu_fallback_failure.borrow_mut().take();
            self.evaluation_working_set.borrow_mut().retire_generation_work();
            self.frame_store.borrow_mut().retire_approximate_media_frames();
            self.decode_residency_waiting.set(None);
            self.media_aggregate_capacity_waiting.set(false);
            self.media_existing_work_waiters.borrow_mut().clear();
            self.media_execution_pressure_waiters.borrow_mut().clear();
            self.media_retry_pending.set(false);
            if let Some(task) = &self.visual_execution {
                task.prune_before(generation);
            }
            if let Some(task) = &self.cpu_fallback_task {
                task.prune_overlay_before(generation);
            }
            self.pending_processor_sources.borrow_mut().clear();
            self.visual_ready.borrow_mut().clear();
            self.visual_failures.borrow_mut().clear();
            self.retire_processor_feedback_view();
            self.media_execution_failures.borrow_mut().clear();
        }
        self.scratch.borrow_mut().bind_effect_execution_generation(generation);
        binding
    }

    #[track_caller]
    fn invalidate_preview_generation(&self) {
        self.current_auxiliary_advisory.borrow_mut().take();
        tracing::trace!(caller = %std::panic::Location::caller(), "Preview generation invalidated");
        self.retire_cpu_fallback_pending();
        self.cpu_fallback_failure.borrow_mut().take();
        self.evaluation_working_set.borrow_mut().retire_generation_work();
        self.frame_store.borrow_mut().retire_approximate_media_frames();
        self.decode_residency_waiting.set(None);
        self.media_aggregate_capacity_waiting.set(false);
        self.media_existing_work_waiters.borrow_mut().clear();
        self.media_execution_pressure_waiters.borrow_mut().clear();
        self.media_retry_pending.set(false);
        let generation =
            self.execution.borrow_mut().invalidate(|| self.scheduler.begin_generation());
        if let Some(task) = &self.visual_execution {
            task.prune_before(generation);
        }
        if let Some(task) = &self.cpu_fallback_task {
            task.prune_overlay_before(generation);
        }
        // Publish cancellation in both original execution domains before
        // retiring their reply capabilities and partially acquired sources.
        self.pending_processor_sources.borrow_mut().clear();
        self.visual_ready.borrow_mut().clear();
        self.visual_failures.borrow_mut().clear();
        self.retire_processor_feedback_view();
        self.media_execution_failures.borrow_mut().clear();
        self.scratch.borrow_mut().bind_effect_execution_generation(generation);
    }

    fn registered_gpu_output_for_key(&self, key: &ViewerPreviewCacheKey) -> Option<O> {
        self.execution.borrow_mut().output_for(key)
    }

    fn stale_frame_for_sequence(
        &self,
        sequence: &Sequence,
        width: u32,
        height: u32,
    ) -> Option<PreviewRasterFrame> {
        self.frame_store.borrow().stale_viewer_frame(sequence.id, width, height)
    }
}

fn join_preview_workers(handles: Vec<JoinHandle<()>>) -> PreviewRuntimeShutdownEvidence {
    let mut evidence = PreviewRuntimeShutdownEvidence {
        schema_version: 4,
        ..PreviewRuntimeShutdownEvidence::default()
    };
    for handle in handles {
        let outcome = PreviewOwnedWorkerShutdown::join(handle);
        match outcome {
            PreviewOwnedWorkerShutdown::Panicked
            | PreviewOwnedWorkerShutdown::PanickedPayloadAbandoned => {
                tracing::warn!("production preview worker panicked during shutdown");
            }
            PreviewOwnedWorkerShutdown::CurrentThreadSkipped => {
                tracing::warn!("production preview shutdown detached its current worker");
            }
            PreviewOwnedWorkerShutdown::TimedOutDetached => {
                tracing::warn!("production preview worker exceeded its shutdown deadline");
            }
            PreviewOwnedWorkerShutdown::NotStarted | PreviewOwnedWorkerShutdown::Terminated => {}
        }
        evidence.record(outcome);
    }
    evidence
}

fn join_preview_workers_until(
    handles: Vec<JoinHandle<()>>,
    deadline: Instant,
) -> (
    PreviewRuntimeShutdownEvidence,
    Vec<PreviewOwnedWorkerShutdown>,
) {
    let mut outcomes = Vec::with_capacity(handles.len());
    let mut evidence = PreviewRuntimeShutdownEvidence {
        schema_version: 4,
        ..PreviewRuntimeShutdownEvidence::default()
    };
    for handle in handles {
        let outcome = PreviewOwnedWorkerShutdown::join_until(handle, deadline);
        outcomes.push(outcome);
        match outcome {
            PreviewOwnedWorkerShutdown::Panicked
            | PreviewOwnedWorkerShutdown::PanickedPayloadAbandoned => {
                tracing::warn!("production preview worker panicked during bounded shutdown");
            }
            PreviewOwnedWorkerShutdown::CurrentThreadSkipped => {
                tracing::warn!("production preview bounded shutdown detached its current worker");
            }
            PreviewOwnedWorkerShutdown::TimedOutDetached => {
                tracing::warn!("production preview worker exceeded its shutdown deadline");
            }
            PreviewOwnedWorkerShutdown::NotStarted | PreviewOwnedWorkerShutdown::Terminated => {}
        }
        evidence.record(outcome);
    }
    (evidence, outcomes)
}

/// Borrowed projection of a resolved evaluation consumed by the GPU producer.
///
/// Preserves the legacy field access of `ResolvedPreviewPlan` while the
/// evaluation itself becomes the single authoritative construction point
/// (output key, elements, color context, reuse policy).
struct ResolvedPlanView {
    processor_sources: Option<super::preview_processor_sources::PreviewProcessorSourceWork>,
    working: Option<super::preview_frame_store::PreviewOwnedWorkingFrame>,
    sampling: mondrian_core::ImageSampling,
    cpu_materialization_active_bytes: u64,
    elements: Arc<[ResolvedPreviewElement]>,
    cache_key: PreviewOutputKey,
    cpu_cache_key: PreviewOutputKey,
    cache_reusable: bool,
    approximation: super::preview_timeline_execution::PreviewEffectApproximation,
    color_context: ProgramColorContext,
    render_cache_identity: Option<mondrian_render_cache::TimelineRenderCacheIdentity>,
}

impl ResolvedPlanView {
    fn processor_source_work(
        &self,
        policy: super::preview_access_mode::PreviewMediaWorkPolicy,
    ) -> super::preview_processor_sources::PreviewProcessorSourceWork {
        self.processor_sources.clone().map_or_else(
            || {
                super::preview_processor_sources::PreviewProcessorSourceWork::from_elements(
                    policy,
                    &self.elements,
                )
            },
            |sources| sources.with_policy(policy),
        )
    }

    /// Project immutable frame authority once. Only existing consumer keys and
    /// reuse admission differ between presentation requests and working output.
    fn from_evaluation(
        evaluation: &ResolvedFrameEvaluation,
        cache_key: PreviewOutputKey,
        cpu_cache_key: PreviewOutputKey,
        cache_reusable: bool,
    ) -> Self {
        Self {
            processor_sources: evaluation.processor_sources.clone(),
            working: evaluation.working.clone(),
            sampling: evaluation.sampling,
            cpu_materialization_active_bytes: evaluation.cpu_materialization_active_bytes,
            elements: Arc::clone(&evaluation.elements),
            cache_key,
            cpu_cache_key,
            cache_reusable,
            approximation: evaluation.approximation,
            color_context: evaluation.color_context.clone(),
            render_cache_identity: evaluation.render_cache_identity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ViewerPreviewGenerationKey {
    sequence_id: SequenceId,
    sequence_revision: mondrian_core::SequenceRevision,
    project_author_generation: u64,
    raster_requirement: PreviewRasterRequirement,
    display_contract_identity: Option<DisplayOutputIdentity>,
    /// Playback Epoch for a running cursor. `None` identifies an idle/still
    /// cursor, whose exact frame remains part of the generation identity.
    playback_epoch: Option<mondrian_playback::PlaybackEpoch>,
    still_frame: Option<i64>,
    width: u32,
    height: u32,
    display_color_space: ColorSpace,
    playing: bool,
    seek_source: crate::app::ui_actions::TimelineSeekSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerPreviewGenerationTransition {
    /// Only final Viewer presentation changed; queued media keys remain valid.
    ViewerOnly,
    /// Decode representation changed; only a running codec Session remains useful.
    Representation,
    /// Source, authoring, transport, or lifecycle authority changed.
    Semantic,
}

impl ViewerPreviewGenerationKey {
    /// Classify which physical playback work remains valid across a rotation.
    ///
    /// Monitor/color contracts and presentation source may rotate final Viewer
    /// work while the queued media keys remain reusable. Output dimensions are
    /// deliberately part of this predicate: a scale change may reuse the open
    /// decoder Session, but old-size queued work would occupy the entire bounded
    /// prefetch window and starve admission of the new Half/Quarter keys.
    fn transition_from(&self, current: &Self) -> ViewerPreviewGenerationTransition {
        let same_decode_authority = self.playing
            && current.playing
            && self.playback_epoch == current.playback_epoch
            && self.sequence_id == current.sequence_id
            && self.sequence_revision == current.sequence_revision
            && self.project_author_generation == current.project_author_generation;
        if !same_decode_authority {
            return ViewerPreviewGenerationTransition::Semantic;
        }
        if self.width == current.width
            && self.height == current.height
            && self.raster_requirement == current.raster_requirement
        {
            ViewerPreviewGenerationTransition::ViewerOnly
        } else {
            ViewerPreviewGenerationTransition::Representation
        }
    }

    fn from_snapshot(
        snapshot: &PreviewExecutionSnapshot<'_>,
        sequence: &Sequence,
        frame: i64,
        width: u32,
        height: u32,
        display_color_space: ColorSpace,
        display_contract_identity: Option<DisplayOutputIdentity>,
        snapshot_requirement: PreviewRasterRequirement,
    ) -> Self {
        let transport = snapshot.transport();
        let playing = transport.is_playing();
        Self {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            project_author_generation: snapshot
                .authoring()
                .map(PreviewAuthoringSnapshot::author_generation)
                .unwrap_or(0),
            raster_requirement: snapshot_requirement,
            display_contract_identity,
            playback_epoch: playing.then(|| transport.epoch()),
            still_frame: (!playing).then_some(frame),
            width,
            height,
            display_color_space,
            playing,
            seek_source: transport.seek_source(),
        }
    }
}

mod input;
pub(crate) use input::*;
mod frame_evaluation;
mod title_assets;
pub(crate) use frame_evaluation::*;
mod diagnostics;
pub use diagnostics::*;
mod evidence;
pub(super) mod grain_calibration;
mod hardware_admission;
mod media_adapter;
use media_adapter::MediaKeyIntent;
mod presentation;
mod request_scheduler;
mod result_pump;
mod service_lifecycle;
mod startup;
pub(crate) use startup::PreviewStartupOwner;
#[cfg(any(test, feature = "validation"))]
pub(crate) use startup::{PreviewStartupCheckpoint, PreviewStartupFailure};
mod timeline_evaluation;
mod title_adapter;

use crate::app::preview_execution::PreviewOutputKey as ViewerPreviewCacheKey;

const fn visual_execution_drain_needs_follow_up(drained: usize) -> bool {
    drained == MEDIA_PREVIEW_MAX_COMPLETED_RESULTS_PER_POLL
}

impl<O: Clone> PreviewProductionRuntime<O> {
    fn consume_decode_residency_candidate_retry(&self) -> bool {
        let Some(access_mode) = self.decode_residency_waiting.get() else {
            return false;
        };
        if !self.decode_residency.admission_ready(access_mode) {
            return false;
        }
        self.decode_residency_waiting.set(None);
        self.observed_decode_residency_retry_revision
            .set(self.decode_residency.actionable_retry_revision());
        true
    }
}

impl<O: Clone> PlaybackPreviewAdapter for PreviewProductionRuntime<O> {
    fn poll_playback_work(
        &self,
        pending_demand: Option<mondrian_playback::FrameDemandIdentity>,
        transport_intent: PreviewTransportIntent,
    ) -> PreviewWorkPoll {
        self.synchronize_transport_intent(transport_intent);
        let mut outcome = self.poll_finished_outcome(pending_demand);
        let dependency_health_was_failed = self.visual_dependency_health_failed.get();
        match self.apply_visual_dependency_refreshes() {
            Ok(invalidated) => outcome.visible_change |= invalidated,
            Err(_) => {
                // The candidate path retains the typed unavailability. Here
                // only the first health transition owns repaint authority for
                // the output/cache invalidation performed by the health seam.
                outcome.visible_change |=
                    !dependency_health_was_failed && self.visual_dependency_health_failed.get();
            }
        }
        outcome.merge(self.pump_visual_execution_results(pending_demand));
        outcome.processor_progress = self.take_visual_processor_progress();
        outcome.merge(self.pump_timeline_render_cache_results());
        outcome.merge(self.pump_cpu_fallback_results());
        outcome.merge(self.pump_processor_source_requests());
        for candidate in self.take_visual_terminal_candidates(pending_demand) {
            if !outcome
                .frame_delivery_candidates
                .iter()
                .any(|existing| existing.identity() == candidate.identity())
            {
                outcome.frame_delivery_candidates.push(candidate);
            }
        }
        if transport_intent.allows_playback_stall_expiration() {
            outcome.merge(self.expire_stalled_realtime_current(pending_demand));
        }
        outcome.candidate_retry_required |= self.consume_decode_residency_candidate_retry();
        self.try_release_settled_transport_media_residency();
        outcome.native_gui_actions =
            std::mem::take(&mut *self.pending_native_visual_actions.borrow_mut());
        let generation = self.execution.borrow().generation();
        let epoch = self.transport_epoch.get();
        let scope = self.current_processor_feedback_scope.get();
        let belongs_to_transport =
            |update: &super::preview_processor_feedback::PreviewProcessorFeedbackUpdate| {
                update.scope.generation == generation && epoch == Some(update.scope.epoch)
            };
        outcome.processor_feedback = self
            .pending_processor_feedback
            .borrow_mut()
            .take()
            .filter(|update| scope == Some(update.scope) && belongs_to_transport(update));
        if let Some(prepared) = self
            .completed_preparation_feedback
            .borrow_mut()
            .take()
            .filter(|update| belongs_to_transport(update))
        {
            if scope == Some(prepared.scope)
                && outcome
                    .processor_feedback
                    .as_ref()
                    .is_none_or(|update| update.feedback.is_empty())
            {
                outcome.processor_feedback = Some(*prepared);
            } else {
                outcome.completed_preparation_feedback = Some(prepared);
            }
        }
        outcome
    }

    fn video_preroll(
        &self,
        request: PreviewVideoPrerollRequest<'_>,
    ) -> Option<PreviewVideoPreroll> {
        // Preroll may be the first Preview entry after App transport starts or
        // restarts. Establish the decoder-family lifecycle before it admits or
        // retains media; a later current GPU candidate must not perform that
        // transition and retire the residency that this owner just proved.
        self.synchronize_transport_intent(request.snapshot().transport().intent());
        let readiness =
            self.playback_video_preroll_readiness(request.snapshot(), request.proxy_demands());
        #[cfg(any(test, feature = "validation"))]
        if let Some(readiness) = readiness {
            self.last_video_preroll_observation.set(Some(readiness));
        }
        readiness
    }
}

impl<O: Clone> Default for PreviewProductionRuntime<O> {
    fn default() -> Self {
        Self::new()
    }
}

impl<O: Clone> Drop for PreviewProductionRuntime<O> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl<O: Clone> PreviewProductionRuntime<O> {
    /// Whether a new resource policy changes the raster of a settled Viewer.
    /// A canonical signal monitor and an admitted Inspector reply keep their scale.
    pub(crate) fn resource_change_resizes_still(
        &self,
        decision: &crate::app::execution_resource_coordination::PreviewExecutionDecision,
    ) -> bool {
        self.raster_requirement.get() == PreviewRasterRequirement::Viewer
            && self.editor_refresh_scale.get().is_none()
            && self.applied_resource_decision.get().is_some_and(|previous| {
                previous.minimum_runtime_scale != decision.minimum_runtime_scale
            })
    }

    /// Apply one immutable product resource decision.
    ///
    /// Preview remains admitted and realtime. Resource policy may release
    /// optional residency on a stronger trim transition; it never changes
    /// source, proxy, color, or terminal semantics. The decision's revision is
    /// diagnostic only and cannot suppress a changed policy.
    pub(crate) fn apply_resource_decision(
        &self,
        decision: &crate::app::execution_resource_coordination::PreviewExecutionDecision,
    ) {
        // Count every complete policy projection so qualification can prove that
        // headless fast paths did not bypass resource coordination. Identical
        // decisions remain cheap and do not reconfigure any owned resource.
        bump(&self.metrics.resource_decision_applications);
        if self.applied_resource_decision.get() == Some(*decision) {
            return;
        }
        let previous = self.applied_resource_decision.replace(Some(*decision));
        if previous.is_none_or(|previous| {
            previous.cpu_composite_working_set != decision.cpu_composite_working_set
                || previous.heterogeneous_effects != decision.heterogeneous_effects
                || previous.effect_cache.max_working_bytes
                    != decision.effect_cache.max_working_bytes
        }) {
            // A pre-DSP attempt cannot retain inputs under a replaced active
            // grant. Optional cache pressure alone does not change its authority.
            self.evaluation_working_set.borrow_mut().retire_preparation_owners();
        }
        bump(&self.metrics.resource_decision_reconfigurations);
        self.heterogeneous_effect_decision.set(decision.heterogeneous_effects);
        self.frame_store.borrow_mut().reconfigure(decision.frame_store);
        self.decode_worker_resources.reconfigure_session_residency(
            mondrian_media::PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(
                decision.frame_store.current_media_working_set_resource_unit_limit,
                self.decode_worker_count.max(1),
            ),
        );
        self.title_task
            .borrow_mut()
            .set_cache_byte_budget(decision.title_cache_budget_bytes);
        self.visual_programs.borrow_mut().reconfigure(decision.visual_program_cache);
        {
            let mut scratch = self.scratch.borrow_mut();
            scratch.reconfigure_effect_execution(EffectExecutionSessionConfig {
                max_cache_entries: decision.effect_cache.max_entries,
                max_cache_bytes: decision.effect_cache.max_bytes,
                max_working_bytes: decision.effect_cache.max_working_bytes,
                max_gpu_plan_entries: decision.effect_cache.max_gpu_plan_entries,
                max_gpu_plan_bytes: decision.effect_cache.max_gpu_plan_bytes,
                max_processor_instances: decision.effect_cache.max_processor_instances,
                max_processor_bytes: decision.effect_cache.max_processor_bytes,
            });
            scratch.reconfigure_cpu_working_set(decision.cpu_composite_working_set);
            scratch.reconfigure_color_execution(decision.cpu_color_processor_capacity);
        }
        self.decode_worker_resources
            .seek_index_cache()
            .reconfigure(decision.seek_index_cache);
        self.decode_worker_resources
            .hardware_device_context_pool()
            .reconfigure(decision.hardware_device_contexts);
        let previous_trim = self.applied_resource_trim.replace(decision.trim);
        let stronger_trim = resource_trim_rank(decision.trim) > resource_trim_rank(previous_trim);
        if !stronger_trim {
            return;
        }
        match decision.trim {
            crate::app::execution_resource_coordination::ResourceTrimRequest::None => {}
            crate::app::execution_resource_coordination::ResourceTrimRequest::Speculative => {
                self.clear_decoder_resource_preview_residency();
                self.decode_worker_resources.hardware_device_context_pool().release_idle();
            }
            crate::app::execution_resource_coordination::ResourceTrimRequest::Aggressive => {
                self.clear_media_preview_residency();
                self.decode_worker_resources.seek_index_cache().clear();
                self.decode_worker_resources.hardware_device_context_pool().release_idle();
            }
        }
    }

    fn record_color_rejection(&self, rejection: PreviewColorRejection) {
        self.last_color_rejection.replace(Some(rejection));
    }

    fn unavailable_gpu_candidate_with_retention(
        &self,
        reason: PreviewUnavailability,
        preserve_current_output: bool,
    ) -> PreviewGpuFrameState {
        tracing::trace!(?reason, "Viewer output unavailable");
        if !preserve_current_output {
            self.clear_terminal_viewer_state();
        }
        bump(&self.metrics.gpu_preview_candidate_unavailable);
        self.unavailability_evidence.borrow_mut().observe(&reason);
        PreviewGpuFrameState::Unavailable(reason)
    }

    fn transparent_gpu_candidate(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> PreviewGpuFrameState {
        self.clear_terminal_viewer_state();
        bump(&self.metrics.gpu_preview_candidate_transparent);
        PreviewGpuFrameState::Transparent(PreviewPresentationCandidate::new(
            (),
            self.playback_presentation_ticket(snapshot),
        ))
    }

    /// Terminal absence is a content discontinuity. Only pending work may
    /// retain a same-scope stale output for later presentation.
    fn clear_terminal_viewer_state(&self) {
        self.current_auxiliary_advisory.borrow_mut().take();
        self.execution.borrow_mut().clear_output();
        self.frame_store.borrow_mut().clear_pinned_viewer_frame();
    }
}

fn resource_trim_rank(
    trim: crate::app::execution_resource_coordination::ResourceTrimRequest,
) -> u8 {
    match trim {
        crate::app::execution_resource_coordination::ResourceTrimRequest::None => 0,
        crate::app::execution_resource_coordination::ResourceTrimRequest::Speculative => 1,
        crate::app::execution_resource_coordination::ResourceTrimRequest::Aggressive => 2,
    }
}

/// Collect preview input color-resolution source counts for one timeline frame.
///
/// This uses the same preview-intent render-plan evaluation as the viewer. It
/// intentionally returns source counts only; output/display differences are
/// handled after Program Output and must not change input interpretation
/// source categories.
pub fn preview_input_color_resolution_counts_for_frame(
    sequence: &Sequence,
    sequences: &[Sequence],
    asset_executable_color_spaces: &HashMap<AssetId, ColorSpace>,
    asset_interpretations: &HashMap<AssetId, AssetMediaInterpretation>,
    color_environment: &mondrian_core::ProjectColorEnvironment,
    frame: i64,
) -> Result<InputColorResolutionSourceCounts, PreviewUnavailability> {
    let color_context =
        sequence
            .settings
            .root_program_color_context(color_environment)
            .map_err(|error| {
                PreviewUnavailability::blocked(
                    PreviewOutputStage::ProgramOutput,
                    format!("invalid Program color context: {error}"),
                )
            })?;
    let target_resolution = preview_execution_resolution(
        sequence.settings.resolution,
        sequence.settings.preview.resolution_scale,
        mondrian_playback::PreviewResolutionScale::Full,
    );
    let demands = crate::app::preview_timeline_execution::collect_preview_timeline_picture_demands(
        sequence,
        sequences,
        frame,
        target_resolution,
        mondrian_playback::PreviewResolutionScale::Full,
        color_context,
    )?;
    let mut counts = InputColorResolutionSourceCounts::default();
    for demand in demands {
        use crate::app::preview_timeline_execution::PreviewTimelinePictureDemand;
        let (asset_id, color_space_override, input_color) = match demand {
            PreviewTimelinePictureDemand::Media(request) => (
                request.asset_id,
                request.color_space_override,
                request.input_color,
            ),
            PreviewTimelinePictureDemand::Auxiliary(request) => {
                let mondrian_core::VisualSourceReference::Asset { asset_id, .. } =
                    request.reference
                else {
                    return Err(PreviewUnavailability::blocked(
                        PreviewOutputStage::MediaResolution,
                        "auxiliary picture source is unbound",
                    ));
                };
                (asset_id, None, request.input_color)
            }
        };
        let executable_color_space = asset_executable_color_spaces.get(&asset_id).copied();
        let asset_interpretation =
            asset_interpretations.get(&asset_id).copied().unwrap_or_default();
        let resolution = resolve_preview_input_color_space(
            color_space_override,
            asset_interpretation,
            executable_color_space,
            &input_color,
        );
        counts.record(resolution.source);
    }
    Ok(counts)
}

#[derive(Default)]
struct PreviewMetrics {
    resource_decision_applications: Cell<u64>,
    resource_decision_reconfigurations: Cell<u64>,
    render_requests: Cell<u64>,
    ready_frames: Cell<u64>,
    loading_frames: Cell<u64>,
    stale_frames: Cell<u64>,
    unavailable_frames: Cell<u64>,
    playback_current_stalled_expirations: Cell<u64>,
    /// Total authoritative timeline resolves through the evaluation
    /// coordinator; deduplicated acquires do not count.
    timeline_resolve_count: Cell<u64>,
    timeline_evaluation_hits: Cell<u64>,
    timeline_evaluation_wait_hits: Cell<u64>,
    timeline_evaluation_misses: Cell<u64>,
    gpu_preview_candidate_requests: Cell<u64>,
    gpu_preview_candidate_ready: Cell<u64>,
    gpu_preview_candidate_current: Cell<u64>,
    gpu_preview_candidate_transparent: Cell<u64>,
    gpu_preview_candidate_loading: Cell<u64>,
    gpu_preview_candidate_unavailable: Cell<u64>,
    gpu_preview_candidate_pixels: Cell<u64>,
    gpu_preview_external_frames_registered: Cell<u64>,
    gpu_preview_external_frames_rejected: Cell<u64>,
    gpu_preview_external_frames_cleared: Cell<u64>,
    input_color_resolution_override: Cell<u64>,
    input_color_resolution_detected_metadata: Cell<u64>,
    input_color_resolution_missing_assume_rec709: Cell<u64>,
    input_color_resolution_missing_rejected: Cell<u64>,
    input_color_resolution_data_texture: Cell<u64>,
    media_proxy_path_hits: Cell<u64>,
    media_proxy_path_misses: Cell<u64>,
    media_proxy_path_stale: Cell<u64>,
    media_proxy_path_bypasses: Cell<u64>,
    media_proxy_generation_requests: Cell<u64>,
    media_proxy_generation_request_dedupes: Cell<u64>,
    scrub_adaptive_normal_requests: Cell<u64>,
    scrub_adaptive_hot_region_requests: Cell<u64>,
    scrub_adaptive_slow_latency_requests: Cell<u64>,
    scrub_adaptive_recovery_requests: Cell<u64>,
    viewer_frame_cache_hits: Cell<u64>,
    viewer_frame_cache_misses: Cell<u64>,
    media_cache_hits: Cell<u64>,
    media_cache_misses: Cell<u64>,
    media_failure_hits: Cell<u64>,
    decode_successes: Cell<u64>,
    decode_startup_preroll_frames: Cell<u64>,
    decode_startup_preroll_total_duration_us: Cell<u64>,
    decode_startup_preroll_max_duration_us: Cell<u64>,
    decode_startup_preroll_queue_wait_total_us: Cell<u64>,
    decode_startup_preroll_queue_wait_max_us: Cell<u64>,
    decode_failures: Cell<u64>,
    decode_timeout_failures: Cell<u64>,
    decode_execution_resource_unavailable_failures: Cell<u64>,
    decode_last_execution_resource_unavailable_operation: Cell<Option<&'static str>>,
    decode_budget_exhausted_failures: Cell<u64>,
    decode_cancellation: RefCell<mondrian_playback::FrameCancellationEvidenceCollector>,
    decode_cancellation_checkpoints: Cell<mondrian_media::PreviewDecodeCancellationEvidence>,
    decode_in_process_cpu_frames: Cell<u64>,
    decode_external_ffmpeg_cpu_rgba_frames: Cell<u64>,
    decode_playback_session_ring_hit_frames: Cell<u64>,
    decode_cache_hit_frames: Cell<u64>,
    decode_playback_cursor_frames: Cell<u64>,
    decode_scrub_cursor_frames: Cell<u64>,
    decode_random_access_still_frames: Cell<u64>,
    decode_total_duration_us: Cell<u64>,
    decode_max_duration_us: Cell<u64>,
    decode_last_duration_us: Cell<u64>,
    decode_queue_wait_total_us: Cell<u64>,
    decode_queue_wait_max_us: Cell<u64>,
    decode_queue_wait_last_us: Cell<u64>,
    decode_current_queue_wait_max_us: Cell<u64>,
    decode_prefetch_queue_wait_max_us: Cell<u64>,
    decode_expired_queue_wait: Cell<PreviewDecodeQueueWaitProfile>,
    decode_seeked_frames: Cell<u64>,
    decode_decoded_frame_count: Cell<u64>,
    decode_max_decoded_frame_count: Cell<u64>,
    decode_threading_none_frames: Cell<u64>,
    decode_threading_frame_frames: Cell<u64>,
    decode_threading_slice_frames: Cell<u64>,
    decode_last_threading_count: Cell<u64>,
    decode_max_threading_count: Cell<u64>,
    decode_stage_durations: Cell<PreviewDecodeStageDurations>,
    decode_max_frame_stage_durations: Cell<PreviewDecodeStageDurations>,
    decode_max_frame_queue_wait_us: Cell<u64>,
    decode_max_frame_bottleneck: Cell<PreviewDecodeBottleneck>,
    decode_access_mode_profiles: Cell<PreviewDecodeAccessModeProfiles>,
    render_timed_frames: Cell<u64>,
    render_total_duration_us: Cell<u64>,
    render_max_duration_us: Cell<u64>,
    render_last_duration_us: Cell<u64>,
    render_stage_durations: Cell<PreviewRenderStageDurations>,
    render_max_frame_stage_durations: Cell<PreviewRenderStageDurations>,
    completion_poll_calls: Cell<u64>,
    completion_poll_results: Cell<u64>,
    completion_poll_total_duration_us: Cell<u64>,
    completion_poll_max_duration_us: Cell<u64>,
    completion_poll_last_duration_us: Cell<u64>,
    completion_poll_max_results_per_poll: Cell<u64>,
    completion_poll_count_budget_exhaustions: Cell<u64>,
    completion_poll_time_budget_exhaustions: Cell<u64>,
    enqueued_jobs: Cell<u64>,
    prefetch_skipped_current_pending: Cell<u64>,
    prefetch_skipped_current_work: Cell<u64>,
    prefetch_skipped_prefetch_backlog: Cell<u64>,
    queue_full_drops: Cell<u64>,
    queue_invalid_access_mode_drops: Cell<u64>,
    queue_evicted_prefetch_jobs: Cell<u64>,
    queue_evicted_still_jobs: Cell<u64>,
    interactive_cancel_requests: Cell<u64>,
    interactive_cancel_scheduler_requests: Cell<u64>,
    interactive_cancel_queued_jobs: Cell<u64>,
    queue_canceled_jobs: Cell<u64>,
    queue_pruned_obsolete_jobs: Cell<u64>,
    queue_promoted_current_jobs: Cell<u64>,
    worker_disconnected_drops: Cell<u64>,
    playback_current_deadline_budget_us: Cell<Option<u64>>,
    playback_current_deadline_assignments: Cell<u64>,
    playback_current_deadline_missing_frame_rate: Cell<u64>,
    playback_current_decode_decisions: Cell<u64>,
    playback_current_drop_late_decisions: Cell<u64>,
    playback_current_sustained_pressure_skips: Cell<u64>,
    playback_current_proxy_or_hardware_recommended_decisions: Cell<u64>,
    playback_current_native_import_unavailable_decisions: Cell<u64>,
    playback_current_hardware_fallback_not_engaged_decisions: Cell<u64>,
    playback_sustained_pressure_events: Cell<u64>,
    playback_sustained_pressure_recoveries: Cell<u64>,
    playback_prefetch_skipped_sustained_pressure: Cell<u64>,
    playback_forward_prefetch_window_frames: Cell<Option<usize>>,
    playback_forward_prefetch_window_evaluations: Cell<u64>,
    playback_forward_prefetch_invalid_frame_rate: Cell<u64>,
    color_input_transform_calls: Cell<u64>,
    color_input_transform_pixels: Cell<u64>,
    color_output_transform_calls: Cell<u64>,
    color_output_transform_pixels: Cell<u64>,
    color_intermediate_transform_calls: Cell<u64>,
    color_intermediate_transform_pixels: Cell<u64>,
    color_rgba8_boundary_calls: Cell<u64>,
    color_stage_plans: Cell<u64>,
    color_stage_total_stages: Cell<u64>,
    color_stage_cpu_input_stages: Cell<u64>,
    color_stage_cpu_output_stages: Cell<u64>,
    color_stage_gpu_color_stages: Cell<u64>,
    color_stage_upload_stages: Cell<u64>,
    color_stage_readback_stages: Cell<u64>,
    color_stage_gpu_blockers: Cell<u64>,
    color_stage_gpu_shader_module_blockers: Cell<u64>,
    color_stage_gpu_ocio_resource_blockers: Cell<u64>,
    color_stage_gpu_wrapper_blockers: Cell<u64>,
    color_stage_gpu_render_pipeline_blockers: Cell<u64>,
    color_stage_gpu_ocio_config_blockers: Cell<u64>,
    color_stage_gpu_ocio_processor_blockers: Cell<u64>,
    color_stage_gpu_ocio_shader_extraction_blockers: Cell<u64>,
    color_stage_pixels: Cell<u64>,
    color_composite_plans: Cell<u64>,
    color_composite_elements: Cell<u64>,
    color_composite_float_linear: Cell<u64>,
    color_composite_legacy_rgba8: Cell<u64>,
    color_composite_legacy_media_blend_mode: Cell<u64>,
    color_composite_legacy_media_transform: Cell<u64>,
    color_composite_legacy_media_effect: Cell<u64>,
    color_composite_legacy_solid_blend_mode: Cell<u64>,
    color_composite_legacy_solid_transform: Cell<u64>,
    color_composite_legacy_solid_effect: Cell<u64>,
    color_composite_legacy_adjustment_blend_mode: Cell<u64>,
    color_composite_legacy_adjustment_effect: Cell<u64>,
    color_composite_blocked_domains: Cell<u64>,
    color_composite_blocked_media_effect_domain: Cell<u64>,
    color_composite_blocked_solid_effect_domain: Cell<u64>,
    color_composite_blocked_adjustment_effect_domain: Cell<u64>,
    cpu_output_fallback_frames: Cell<u64>,
    cpu_output_fallback_pixels: Cell<u64>,
    preview_gpu_output_blocker_frames: Cell<u64>,
    preview_gpu_output_blocker_breakdown:
        RefCell<crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlockerBreakdown>,
    gpu_compositing: RefCell<mondrian_renderer::GpuCompositingDiagnostics>,
}

fn bump(counter: &Cell<u64>) {
    counter.set(counter.get().saturating_add(1));
}

fn add_cell(counter: &Cell<u64>, delta: u64) {
    counter.set(counter.get().saturating_add(delta));
}

// Stack-local timings only: no retained media, scheduling decisions or receipts.
struct PreviewWorkObservation {
    frame: i64,
    step: &'static str,
    started: Instant,
}
impl PreviewWorkObservation {
    fn new(frame: i64, step: &'static str) -> Self {
        Self { frame, step, started: Instant::now() }
    }
    fn next(&mut self, step: &'static str) {
        self.observe();
        self.step = step;
        self.started = Instant::now();
    }
    fn observe(&self) {
        let elapsed_us = app_duration_us(self.started.elapsed());
        if elapsed_us >= 5_000 {
            tracing::debug!(
                frame = self.frame,
                step = self.step,
                elapsed_us,
                "slow Preview work step"
            );
        }
    }
}
impl Drop for PreviewWorkObservation {
    fn drop(&mut self) {
        self.observe();
    }
}

fn app_duration_us(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
fn preview_dimensions_for_sequence(sequence: &Sequence) -> (u32, u32) {
    preview_dimensions_for_sequence_at_runtime_scale(
        sequence,
        mondrian_playback::PreviewResolutionScale::Full,
    )
}

fn preview_dimensions_for_snapshot(
    snapshot: &PreviewExecutionSnapshot<'_>,
    sequence: &Sequence,
    requirement: PreviewRasterRequirement,
) -> (u32, u32) {
    let resolution = requirement.execution_resolution(
        sequence.settings.resolution,
        sequence.settings.preview.resolution_scale,
        snapshot.transport().runtime_scale(),
    );
    (resolution.width, resolution.height)
}

#[cfg(test)]
fn preview_dimensions_for_sequence_at_runtime_scale(
    sequence: &Sequence,
    runtime_scale: mondrian_playback::PreviewResolutionScale,
) -> (u32, u32) {
    let resolution = preview_execution_resolution(
        sequence.settings.resolution,
        sequence.settings.preview.resolution_scale,
        runtime_scale,
    );
    (resolution.width, resolution.height)
}

fn preview_display_color_space(
    sequence: &Sequence,
    engine: &mondrian_core::ColorEngine,
    viewer_display_management: &mondrian_core::DisplayManagementPolicy,
    display_snapshot: Option<&DisplayOutputSnapshot>,
) -> Result<ColorSpace, crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker> {
    let sequence_output = sequence.settings.color.program_output.color_space;
    let resolved = viewer_display_management
        .resolve_output_color_space(engine, sequence_output)
        .map_err(|error| {
            crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "display_policy_resolution".to_owned(),
                reason: error.to_string(),
            }
        })?;

    if !matches!(
        viewer_display_management.calibration(),
        mondrian_core::DisplayCalibrationPolicy::Disabled
    ) {
        let calibrated_source = preview_icc_display_color_space(display_snapshot)?;
        if calibrated_source != resolved {
            return Err(
                crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker::UnsupportedFeature {
                    feature: "display_calibration_source_drift".to_owned(),
                    reason: format!(
                        "display contract calibrates {calibrated_source:?}, but policy resolves {resolved:?}"
                    ),
                },
            );
        }
    }

    Ok(resolved)
}

fn preview_icc_display_color_space(
    display_snapshot: Option<&DisplayOutputSnapshot>,
) -> Result<ColorSpace, crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker> {
    let Some(snapshot) = display_snapshot else {
        return Err(
            crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "icc_preview_color_space_resolution".to_owned(),
                reason: "ICC device calibration requires the display output contract to provide a resolved monitor color space before preview scheduling".to_owned(),
            },
        );
    };

    if !snapshot.is_valid() {
        return Err(preview_blockers_from_snapshot(snapshot)
            .into_iter()
            .next()
            .unwrap_or_else(|| {
                crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker::UnsupportedFeature {
                    feature: "display_output_contract_invalid".to_owned(),
                    reason: "display output contract is invalid for ICC preview scheduling"
                        .to_owned(),
                }
            }));
    }

    match snapshot.monitor_profile_status {
        MonitorProfileStatus::ManagedIccCalibration { source_color_space, .. } => {
            Ok(source_color_space)
        }
        MonitorProfileStatus::ManagedColorSpace {
            source: mondrian_core::display_contract::MonitorProfileSource::OsIccProfile,
            ..
        } => Err(
            crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "icc_monitor_calibration_processor".to_owned(),
                reason: "OS ICC profile was marked managed without a renderer calibration processor; preview refuses the uncalibrated output".to_owned(),
            },
        ),
        ref status => Err(
            crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "icc_preview_color_space_resolution".to_owned(),
                reason: format!(
                    "display output contract did not resolve ICC profile to a managed color space: {status}"
                ),
            },
        ),
    }
}

fn playback_deadline_remaining_us(deadline_at: Option<Instant>) -> Option<u64> {
    deadline_at.map(|deadline| {
        deadline
            .saturating_duration_since(Instant::now())
            .as_micros()
            .min(u128::from(u64::MAX)) as u64
    })
}

fn media_preview_result_is_startup_preroll(result: &MediaPreviewResult) -> bool {
    result.priority == MediaPreviewRequestPriority::Prefetch
        && result.access_mode == PreviewDecodeAccessMode::PlaybackCursor
        && result.deadline_at.is_some()
}

const fn worker_disconnect_is_terminal_health_failure(
    configured_worker_count: usize,
    shutdown_requested: bool,
    health_already_failed: bool,
) -> bool {
    configured_worker_count > 0 && !shutdown_requested && !health_already_failed
}

#[cfg(test)]
mod worker_health_contract_tests {
    use super::worker_disconnect_is_terminal_health_failure;

    #[test]
    fn only_first_unexpected_configured_worker_disconnect_is_terminal() {
        assert!(worker_disconnect_is_terminal_health_failure(
            1, false, false
        ));
        assert!(!worker_disconnect_is_terminal_health_failure(
            0, false, false
        ));
        assert!(!worker_disconnect_is_terminal_health_failure(
            1, true, false
        ));
        assert!(!worker_disconnect_is_terminal_health_failure(
            1, false, true
        ));
    }
}

#[cfg(test)]
#[path = "preview_runtime/tests.rs"]
mod tests;

#[derive(Clone)]
struct VisualExecutionFailureView {
    detail: String,
    blocked: Option<std::sync::Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    native_wait: Option<Arc<crate::openfx_host::OpenFxInstanceWait>>,
    terminal: Option<PreviewUnavailability>,
    preparation_interest:
        Option<std::sync::Weak<super::preview_timeline_execution::PreviewTimelineWorkInterest>>,
}

impl VisualExecutionFailureView {
    fn unavailability(&self, stage: PreviewOutputStage) -> PreviewUnavailability {
        // The actual processor bank receipt is authoritative user-blocked
        // evidence, including when a nested adapter reports a generic failure.
        if self.blocked.is_some() {
            let stage = self.terminal.as_ref().map_or(stage, PreviewUnavailability::stage);
            PreviewUnavailability::blocked(stage, self.detail.clone())
        } else {
            self.terminal
                .clone()
                .unwrap_or_else(|| PreviewUnavailability::failed(stage, self.detail.clone()))
        }
    }

    fn retry_is_ready(&self) -> bool {
        self.native_wait.as_ref().is_some_and(|wait| wait.is_ready())
    }

    fn preparation_owner_is_active(&self) -> bool {
        self.preparation_interest
            .as_ref()
            .is_none_or(|interest| interest.upgrade().is_some())
    }
}
