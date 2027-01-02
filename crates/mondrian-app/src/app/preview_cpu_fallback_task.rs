//! Bounded background CPU execution for Viewer GPU fallback.
//!
//! The Window thread may request fallback, but never performs full-frame CPU
//! composition itself. This owner accepts at most one queued request behind
//! the executing request and publishes immutable raster results back to the
//! Preview Runtime. Generation/epoch authority remains with that Runtime.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use mondrian_playback::PlaybackEpoch;
use mondrian_render_cache::{TimelineRenderCacheFrame, TimelineRenderCacheIdentity};
use mondrian_renderer::{
    color::RenderColorStageDiagnostics, CpuColorFrame, RenderColorTransformDiagnostics,
    TimelineCompositeDiagnostics, TimelineCompositeScratch,
};
use mondrian_timeline::sequence::ProgramColorContext;

use super::preview_cpu_execution::{
    present_preview_working_with_signal_monitoring, PreviewCpuExecutionDurations,
    PreviewWorkingCompositeOutput,
};
use super::preview_execution::{NativeFrameAuthoring, PreviewNativeFrameOrigins, PreviewOutputKey};
use super::preview_processor_feedback::{
    PreviewProcessorProgressPublisher, PreviewProcessorProgressUpdate, PreviewProgressSlot,
};
use super::preview_raster_frame::{
    preview_raster_presentation_contract, preview_raster_resource_key, PreviewRasterFrame,
};
use super::preview_runtime::PreviewOwnedWorkerShutdown;
use super::preview_viewer_overlay::{
    OpenFxViewerDraw, OpenFxViewerLayerProjection, ViewerOverlayBinding, ViewerOverlaySlot,
    ViewerOverlayWorker,
};
use super::preview_viewer_plan::ResolvedPreviewElement;
use super::preview_work_notification::PreviewWorkNotifier;

/// The selected consumer decides whether the working result crosses CPU display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewCpuOutputTarget {
    Raster,
    WorkingGpu,
}

/// Exact correlation for a single CPU execution and its GPU continuation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewCpuFallbackAttempt {
    pub(crate) generation: u64,
    pub(crate) epoch: PlaybackEpoch,
    pub(crate) semantic_key: PreviewOutputKey,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) intent: super::preview_execution::PreviewPlaybackIntent,
    pub(crate) target: PreviewCpuOutputTarget,
    pub(crate) candidate_id: Option<u64>,
    pub(crate) reusable: bool,
    /// This attempt was admitted without a current presentation demand.
    pub(crate) speculative: bool,
}

/// The existing one pending slot retains metadata, never a second pixel cache.
pub(crate) struct PreviewCpuFallbackPending {
    /// Only the original terminal receipt survives an early admission stop.
    pub(crate) deferred_stop: Option<Box<PreviewCpuFallbackStopped>>,
    pub(crate) attempt: PreviewCpuFallbackAttempt,
    pub(crate) cancellation: mondrian_core::ExecutionCancellationToken,
    pub(crate) completion: Option<PreviewCpuFallbackCompletion>,
}

pub(crate) enum PreviewCpuFallbackCompletion {
    WorkingGpu {
        _resource: mondrian_playback::ViewerFrameResourceLease,
        native_frames: Option<PreviewNativeFrameOrigins>,
    },
    Raster {
        native_frames: Option<(String, PreviewNativeFrameOrigins)>,
    },
}

const REQUEST_CAPACITY: usize = 1;
const RESULT_CAPACITY: usize = 1;

pub(crate) struct PreviewCpuFallbackRequest {
    pub(crate) start_deadline: Option<Instant>,
    pub(crate) source_work: Option<super::preview_processor_sources::PreviewProcessorSourceWork>,
    pub(crate) native_frame_authoring: Option<NativeFrameAuthoring>,
    pub(crate) viewer_edit_confirmation:
        Option<super::preview_viewer_overlay::ViewerEditConfirmation>,
    pub(crate) attempt: Option<PreviewCpuFallbackAttempt>,
    pub(crate) output_target: PreviewCpuOutputTarget,
    pub(crate) interactive_approximation: bool,
    pub(crate) native_gui_work: Option<super::preview_native_gui::PreviewNativeGuiWorkBatch>,
    pub(crate) cpu_materialization_active_bytes: u64,
    pub(crate) cpu_working_set_grant: mondrian_renderer::TimelineCpuWorkingSetGrant,
    pub(crate) effect_session_config: mondrian_effects::EffectExecutionSessionConfig,
    pub(crate) cancellation: mondrian_core::ExecutionCancellationToken,
    pub(crate) generation: u64,
    pub(crate) epoch: PlaybackEpoch,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) elements: Arc<[ResolvedPreviewElement]>,
    pub(crate) color_context: ProgramColorContext,
    pub(crate) render_cache_identity: Option<TimelineRenderCacheIdentity>,
    pub(crate) sampling: mondrian_core::ImageSampling,
    pub(crate) cached_working: Option<CpuColorFrame>,
    pub(crate) monitoring_tap: mondrian_core::ProgramScopesTap,
    pub(crate) monitoring_settings: mondrian_core::SignalMonitoringSettings,
    // Pixel/source fields retire before this work charge.
    pub(crate) working_reservation: Option<mondrian_playback::ViewerFrameWorkLease>,
    pub(crate) auxiliary_work_reservation:
        Option<super::preview_auxiliary::PreviewAuxiliaryWorkReservation>,
}

impl PreviewCpuFallbackRequest {
    fn explicit_stop(&self) -> Option<mondrian_effects::EffectProcessorStopReason> {
        use mondrian_core::execution_cancellation::ExecutionCancellationReason;
        use mondrian_effects::EffectProcessorStopReason;
        self.cancellation.reason().map(|reason| match reason {
            ExecutionCancellationReason::FrameReplaced => EffectProcessorStopReason::FrameReplaced,
            ExecutionCancellationReason::Canceled => EffectProcessorStopReason::Canceled,
        })
    }

    fn execution_deadline(&self) -> Option<std::time::Instant> {
        [
            self.cancellation.deadline(),
            self.source_work.as_ref().and_then(|work| work.deadline()),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

pub(crate) struct PreviewCpuFallbackReady {
    pub(crate) attempt: Option<PreviewCpuFallbackAttempt>,
    pub(crate) generation: u64,
    pub(crate) epoch: PlaybackEpoch,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) frame: super::preview_frame_store::PreviewViewerCpuFrame,
    pub(crate) execution: PreviewCpuFallbackExecutionEvidence,
    pub(crate) render_cache_frame: Option<TimelineRenderCacheFrame>,
    // Payload and cache-frame owners retire before their shared charge.
    pub(crate) working_resource: Option<mondrian_playback::ViewerFrameResourceLease>,
}

pub(crate) struct PreviewCpuFallbackExecutionEvidence {
    pub(crate) composite_diagnostics: TimelineCompositeDiagnostics,
    pub(crate) input_color_diagnostics: Vec<RenderColorTransformDiagnostics>,
    pub(crate) input_color_stage_diagnostics: RenderColorStageDiagnostics,
    pub(crate) color_diagnostics: Option<RenderColorTransformDiagnostics>,
    pub(crate) monitor_color_diagnostics: Option<RenderColorTransformDiagnostics>,
    pub(crate) color_stage_diagnostics: RenderColorStageDiagnostics,
    pub(crate) execution_durations: PreviewCpuExecutionDurations,
    pub(crate) processor_feedback: mondrian_effects::EffectProcessorFeedbackBatch,
    pub(crate) native_frames: Option<PreviewNativeFrameOrigins>,
}

pub(crate) struct PreviewCpuFallbackFailed {
    pub(crate) unavailability: super::preview_unavailability::PreviewUnavailability,
    pub(crate) attempt: Option<PreviewCpuFallbackAttempt>,
    pub(crate) generation: u64,
    pub(crate) epoch: PlaybackEpoch,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) reason: String,
    pub(crate) blocked: Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    pub(crate) exclusive_instance_wait: Option<mondrian_core::EffectProcessorOwnerId>,
}

#[derive(Debug)]
pub(crate) struct PreviewCpuFallbackStopped {
    /// Time already spent on this worker before the terminal receipt.
    pub(crate) elapsed: std::time::Duration,
    pub(crate) delivery_deadline: Option<Instant>,
    pub(crate) attempt: Option<PreviewCpuFallbackAttempt>,
    pub(crate) generation: u64,
    pub(crate) epoch: PlaybackEpoch,
    pub(crate) output_key: PreviewOutputKey,
    pub(crate) demand_identity: Option<mondrian_playback::FrameDemandIdentity>,
    pub(crate) reason: mondrian_effects::EffectProcessorStopReason,
}

#[derive(Debug, thiserror::Error)]
enum PreviewCpuFallbackFailure {
    #[error(transparent)]
    Execution(#[from] super::preview_cpu_execution::PreviewCpuExecutionError),
    #[error("{0}")]
    Adapter(String),
    #[error("Viewer CPU invocation stopped: {0:?}")]
    Stopped(mondrian_effects::EffectProcessorStopReason),
}
impl PreviewCpuFallbackFailure {
    fn unavailability(&self) -> super::preview_unavailability::PreviewUnavailability {
        use super::preview_unavailability::{PreviewOutputStage, PreviewUnavailability};
        let reason = match self {
            Self::Execution(error) => error.unavailability(),
            Self::Adapter(detail) => {
                PreviewUnavailability::failed(PreviewOutputStage::TimelineComposite, detail.clone())
            }
            Self::Stopped(reason) => PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineComposite,
                format!("Viewer CPU invocation stopped: {reason:?}"),
            ),
        };
        if self.processor_blocked().is_some() {
            PreviewUnavailability::blocked(reason.stage(), reason.detail())
        } else {
            reason
        }
    }

    fn exclusive_instance_wait(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        match self {
            Self::Execution(error) => error.exclusive_instance_wait(),
            Self::Adapter(_) | Self::Stopped(_) => None,
        }
    }

    fn processor_blocked(&self) -> Option<&Arc<mondrian_effects::EffectProcessorFeedbackReceipt>> {
        match self {
            Self::Execution(error) => error.processor_blocked(),
            Self::Adapter(_) | Self::Stopped(_) => None,
        }
    }
}

pub(crate) enum PreviewCpuFallbackResult {
    SourceRequest(Box<super::preview_processor_sources::PreviewProcessorSourceRequest>),
    NativeQuestion(super::preview_native_gui::NativeVisualQuestionPresentation),
    NativeGuiAction(Box<super::preview_native_gui::NativeVisualGuiActionDelivery>),
    Ready(Box<PreviewCpuFallbackReady>),
    Failed(Box<PreviewCpuFallbackFailed>),
    Stopped(Box<PreviewCpuFallbackStopped>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewCpuFallbackSubmission {
    Scheduled,
    Busy,
    Disconnected,
}

pub(crate) struct PreviewCpuFallbackTask {
    requests: Option<mpsc::SyncSender<PreviewCpuFallbackRequest>>,
    wake: Option<mpsc::SyncSender<()>>,
    results: Option<mpsc::Receiver<PreviewCpuFallbackResult>>,
    progress: Arc<PreviewProgressSlot>,
    worker: Option<JoinHandle<()>>,
    overlay: Arc<ViewerOverlaySlot>,
}

impl PreviewCpuFallbackTask {
    pub(crate) fn new(work_notifier: PreviewWorkNotifier) -> Result<Self, std::io::Error> {
        let (request_tx, request_rx) = mpsc::sync_channel(REQUEST_CAPACITY);
        let (result_tx, result_rx) = mpsc::sync_channel(RESULT_CAPACITY);
        // Frame work and Interact have separate bounded owners. One pending
        // notification is enough to recheck both after an idle wait.
        let (wake_tx, wake_rx) = mpsc::sync_channel(1);
        let progress = Arc::new(PreviewProgressSlot::default());
        let worker_progress = Arc::clone(&progress);
        let overlay = Arc::new(ViewerOverlaySlot::default());
        let worker_overlay = Arc::clone(&overlay);
        let worker = thread::Builder::new()
            .name("mondrian-preview-cpu-fallback".to_owned())
            .spawn(move || {
                cpu_fallback_worker(
                    request_rx,
                    wake_rx,
                    result_tx,
                    work_notifier,
                    worker_overlay,
                    worker_progress,
                )
            })?;
        Ok(Self {
            requests: Some(request_tx),
            wake: Some(wake_tx),
            results: Some(result_rx),
            worker: Some(worker),
            progress,
            overlay,
        })
    }

    pub(crate) fn submit(
        &self,
        request: PreviewCpuFallbackRequest,
    ) -> PreviewCpuFallbackSubmission {
        let Some(requests) = self.requests.as_ref() else {
            return PreviewCpuFallbackSubmission::Disconnected;
        };
        match requests.try_send(request) {
            Ok(()) => {
                self.wake_worker();
                PreviewCpuFallbackSubmission::Scheduled
            }
            Err(mpsc::TrySendError::Full(_)) => PreviewCpuFallbackSubmission::Busy,
            Err(mpsc::TrySendError::Disconnected(_)) => PreviewCpuFallbackSubmission::Disconnected,
        }
    }

    fn wake_worker(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    pub(crate) fn take_progress(&self) -> Option<PreviewProcessorProgressUpdate> {
        self.results.as_ref()?;
        self.progress.take()
    }

    pub(crate) fn try_poll(&self) -> Option<PreviewCpuFallbackResult> {
        self.results.as_ref()?.try_recv().ok()
    }

    pub(crate) fn submit_overlay_input(
        &self,
        generation: u64,
        binding: ViewerOverlayBinding,
        input: crate::openfx_host::OverlayInput,
    ) -> Option<super::preview_viewer_overlay::ViewerOverlayInputReply> {
        let reply = self.overlay.submit_input(generation, binding, input)?;
        self.wake_worker();
        Some(reply)
    }

    pub(crate) fn submit_private_state(
        &self,
        generation: u64,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        frame: super::preview_viewer_overlay::PresentedOpenFxFrame,
        deadline: Instant,
        button: Option<String>,
    ) -> Option<super::preview_viewer_overlay::PrivateStateReply> {
        let reply = self
            .overlay
            .submit_private_state(generation, occurrence, frame, deadline, button)?;
        self.wake_worker();
        Some(reply)
    }

    pub(crate) fn submit_parametric_background(
        &self,
        generation: u64,
        binding: super::preview_viewer_overlay::ParametricBackgroundBinding,
    ) -> Option<super::preview_viewer_overlay::ParametricBackgroundReply> {
        let reply = self.overlay.submit_parametric_background(generation, binding)?;
        self.wake_worker();
        Some(reply)
    }

    pub(crate) fn submit_overlay_draw(
        &self,
        generation: u64,
        binding: ViewerOverlayBinding,
    ) -> bool {
        let queued = self.overlay.replace(generation, binding);
        if queued {
            self.wake_worker();
        }
        queued
    }

    pub(crate) fn has_overlay_draw(&self, generation: u64) -> bool {
        self.overlay.has_completed(generation)
    }

    pub(crate) fn take_overlay_draw(
        &self,
        generation: u64,
        binding: &ViewerOverlayBinding,
    ) -> Option<OpenFxViewerDraw> {
        self.overlay.take_completed(generation, binding)
    }

    pub(crate) fn cancel_overlay_draw(&self) {
        self.overlay.cancel();
    }

    pub(crate) fn prune_overlay_before(&self, generation: u64) {
        self.overlay.prune_before(generation);
    }

    pub(crate) fn shutdown_and_wait(mut self) -> PreviewOwnedWorkerShutdown {
        self.stop_worker()
    }

    pub(crate) fn shutdown_until(mut self, deadline: Instant) -> PreviewOwnedWorkerShutdown {
        self.stop_worker_until(deadline)
    }

    pub(crate) fn begin_shutdown(&mut self) {
        self.overlay.close();
        self.requests.take();
        self.wake.take();
        self.results.take();
    }

    fn stop_worker(&mut self) -> PreviewOwnedWorkerShutdown {
        self.begin_shutdown();
        self.worker.take().map_or(
            PreviewOwnedWorkerShutdown::NotStarted,
            PreviewOwnedWorkerShutdown::join,
        )
    }

    fn stop_worker_until(&mut self, deadline: Instant) -> PreviewOwnedWorkerShutdown {
        self.begin_shutdown();
        self.worker.take().map_or(PreviewOwnedWorkerShutdown::NotStarted, |worker| {
            PreviewOwnedWorkerShutdown::join_until(worker, deadline)
        })
    }
}

impl Drop for PreviewCpuFallbackTask {
    fn drop(&mut self) {
        match self.stop_worker_until(Instant::now()) {
            PreviewOwnedWorkerShutdown::Panicked
            | PreviewOwnedWorkerShutdown::PanickedPayloadAbandoned => {
                tracing::warn!("Preview CPU fallback worker panicked during shutdown");
            }
            PreviewOwnedWorkerShutdown::CurrentThreadSkipped => {
                tracing::warn!("Preview CPU fallback shutdown detached its current worker");
            }
            PreviewOwnedWorkerShutdown::TimedOutDetached => {
                tracing::warn!("Preview CPU fallback Drop detached its active worker");
            }
            PreviewOwnedWorkerShutdown::NotStarted | PreviewOwnedWorkerShutdown::Terminated => {}
        }
    }
}

fn preview_cpu_scratch() -> TimelineCompositeScratch {
    let policy = super::execution_resource_coordination::visual_processor_policy(
        mondrian_renderer::TimelineCpuExecutionPolicy::default(),
    );
    let mut scratch = TimelineCompositeScratch::default();
    scratch.reconfigure_cpu_execution(policy);
    scratch
}

fn cpu_fallback_worker(
    requests: mpsc::Receiver<PreviewCpuFallbackRequest>,
    wake: mpsc::Receiver<()>,
    results: mpsc::SyncSender<PreviewCpuFallbackResult>,
    work_notifier: PreviewWorkNotifier,
    overlay: Arc<ViewerOverlaySlot>,
    progress: Arc<PreviewProgressSlot>,
) {
    let _exit_notification = work_notifier.worker_exit_notification();
    let mut scratch = preview_cpu_scratch();
    loop {
        // Frame work has priority at each dispatch boundary. Only this worker
        // may call the native instance after it has produced the retained frame.
        let mut request = match requests.try_recv() {
            Ok(request) => request,
            Err(mpsc::TryRecvError::Empty) => {
                let idle_poll = std::time::Duration::from_millis(20);
                let wait =
                    overlay.dispatch_delay(Instant::now()).unwrap_or(idle_poll).min(idle_poll);
                if wait.is_zero() {
                    scratch.reconcile_processor_guis();
                    if overlay.dispatch_next(&mut scratch) {
                        work_notifier.result_became_pollable();
                    }
                } else if wake.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
                    // A disappeared GUI can require settlement without a producer wake.
                    scratch.reconcile_processor_guis();
                }
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
        };
        let started_at = Instant::now();
        scratch.reconcile_processor_guis();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let scope = super::preview_processor_feedback::PreviewProcessorFeedbackScope::scalar(
                &request.output_key,
                request.generation,
                request.epoch,
            );
            let action_results = results.clone();
            let action_notifier = work_notifier.clone();
            let question_results = results.clone();
            let question_notifier = work_notifier.clone();
            let question_service = request.native_gui_work.take().and_then(|work| {
                work.service(
                    RESULT_CAPACITY,
                    move |presentation| {
                        if presentation.scope() != scope {
                            presentation.dismiss();
                            return false;
                        }
                        if question_results
                            .try_send(PreviewCpuFallbackResult::NativeQuestion(presentation))
                            .is_ok()
                        {
                            question_notifier.result_became_pollable();
                            true
                        } else {
                            false
                        }
                    },
                    move |action| {
                        if action_results
                            .try_send(PreviewCpuFallbackResult::NativeGuiAction(Box::new(action)))
                            .is_ok()
                        {
                            action_notifier.result_became_pollable();
                            true
                        } else {
                            false
                        }
                    },
                )
            });
            let progress = Arc::clone(&progress);
            let progress_notifier = work_notifier.clone();
            let progress_publication =
                move |receipt: &mondrian_effects::EffectProcessorProgressReceipt| {
                    progress.publish(scope, receipt, &progress_notifier);
                };
            let sink = PreviewProcessorProgressPublisher::new_observer(
                question_service,
                progress_publication,
            );
            let mut publish_source =
                |source| match results.try_send(PreviewCpuFallbackResult::SourceRequest(source)) {
                    Ok(()) => {
                        work_notifier.result_became_pollable();
                        Ok(())
                    }
                    Err(mpsc::TrySendError::Full(PreviewCpuFallbackResult::SourceRequest(
                        request,
                    ))) => Err(mpsc::TrySendError::Full(request)),
                    Err(mpsc::TrySendError::Disconnected(
                        PreviewCpuFallbackResult::SourceRequest(request),
                    )) => Err(mpsc::TrySendError::Disconnected(request)),
                    _ => unreachable!("source publication returns its original payload"),
                };
            let mut source_client = request.source_work.as_ref().map(|work| {
                super::preview_processor_sources::PreviewProcessorSourceClient::new(
                    scope,
                    work,
                    &mut publish_source,
                )
                .with_resolved_inputs(&request.elements)
            });
            let confirmation = request
                .viewer_edit_confirmation
                .filter(|confirmation| confirmation.arm(&mut scratch));
            let result = execute_cpu_fallback_observed(
                &request,
                &mut scratch,
                mondrian_effects::EffectProcessorObservation { sink: Some(sink), deadline: None },
                source_client.as_mut(),
            );
            if let Some(confirmation) = confirmation {
                confirmation.clear(&mut scratch);
            }
            result
        }))
        .unwrap_or_else(|_| {
            scratch = preview_cpu_scratch();
            Err(PreviewCpuFallbackFailure::Adapter(
                "Viewer CPU fallback worker panicked".to_owned(),
            ))
        });
        let result = classify_cpu_fallback_terminal(&request, result);
        if let Err(PreviewCpuFallbackFailure::Stopped(reason)) = &result {
            let reason = *reason;
            let stopped = PreviewCpuFallbackStopped {
                elapsed: started_at.elapsed(),
                delivery_deadline: request.execution_deadline(),
                attempt: request.attempt.take(),
                generation: request.generation,
                epoch: request.epoch,
                output_key: request.output_key.clone(),
                demand_identity: request
                    .source_work
                    .as_ref()
                    .and_then(|work| work.current_demand_identity()),
                reason,
            };
            // A bounded terminal send must not retain source pixels or their
            // original active reservations while the consumer drains progress.
            drop(request);
            if results.send(PreviewCpuFallbackResult::Stopped(Box::new(stopped))).is_err() {
                break;
            }
            work_notifier.result_became_pollable();
            continue;
        }
        let result = match result {
            Ok((frame, execution, render_cache_frame)) => {
                let resource_completion = match &frame {
                    super::preview_frame_store::PreviewViewerCpuFrame::Raster(_) => Ok(None),
                    super::preview_frame_store::PreviewViewerCpuFrame::Working(frame) => {
                        let actual_bytes = frame
                            .rgba_f32()
                            .data
                            .capacity()
                            .checked_mul(std::mem::size_of::<[f32; 4]>());
                        match request.working_reservation.take() {
                            Some(work) => match actual_bytes {
                                Some(bytes) => work.finish(bytes).map(Some).map_err(Some),
                                None => Err(Some(work)),
                            },
                            None => Err(None),
                        }
                    }
                };
                let working_resource = match resource_completion {
                    Ok(resource) => resource,
                    Err(refused_work) => {
                        // No pixel owner may cross a potentially blocking failure send.
                        // Retire the allocation before releasing its admitted work charge.
                        drop(frame);
                        drop(render_cache_frame);
                        drop(execution);
                        drop(refused_work);
                        if results.send(PreviewCpuFallbackResult::Failed(Box::new(PreviewCpuFallbackFailed {
                            attempt: request.attempt, generation: request.generation, epoch: request.epoch,
                            output_key: request.output_key, blocked: None,
                            exclusive_instance_wait: None,
                            unavailability: super::preview_unavailability::PreviewUnavailability::blocked(
                                super::preview_unavailability::PreviewOutputStage::FramePackaging,
                                "Viewer working capacity exceeds its pre-allocation reservation",
                            ),
                            reason: "Viewer working capacity exceeds its pre-allocation reservation".to_owned(),
                        }))).is_err() { break; }
                        work_notifier.result_became_pollable();
                        continue;
                    }
                };
                PreviewCpuFallbackResult::Ready(Box::new(PreviewCpuFallbackReady {
                    attempt: request.attempt,
                    working_resource,
                    generation: request.generation,
                    epoch: request.epoch,
                    output_key: request.output_key,
                    frame,
                    execution,
                    render_cache_frame,
                }))
            }
            Err(reason) => PreviewCpuFallbackResult::Failed(Box::new(PreviewCpuFallbackFailed {
                attempt: request.attempt,
                generation: request.generation,
                epoch: request.epoch,
                output_key: request.output_key,
                blocked: reason.processor_blocked().map(Arc::clone),
                exclusive_instance_wait: reason.exclusive_instance_wait(),
                unavailability: reason.unavailability(),
                reason: reason.to_string(),
            })),
        };
        if results.send(result).is_err() {
            break;
        }
        work_notifier.result_became_pollable();
    }
}

fn classify_cpu_fallback_terminal<T>(
    request: &PreviewCpuFallbackRequest,
    result: Result<T, PreviewCpuFallbackFailure>,
) -> Result<T, PreviewCpuFallbackFailure> {
    use mondrian_effects::EffectProcessorStopReason;

    // A late attempt has lost authority to publish pixels or a semantic
    // failure. Preserve explicit generation revocation ahead of the deadline.
    if let Some(reason) = request.explicit_stop() {
        Err(PreviewCpuFallbackFailure::Stopped(reason))
    } else if request.execution_deadline().is_some_and(|at| std::time::Instant::now() >= at) {
        Err(PreviewCpuFallbackFailure::Stopped(
            EffectProcessorStopReason::DeadlineExpired,
        ))
    } else {
        result
    }
}

#[cfg(test)]
fn execute_cpu_fallback(
    request: &PreviewCpuFallbackRequest,
    scratch: &mut TimelineCompositeScratch,
) -> Result<
    (
        super::preview_frame_store::PreviewViewerCpuFrame,
        PreviewCpuFallbackExecutionEvidence,
        Option<TimelineRenderCacheFrame>,
    ),
    PreviewCpuFallbackFailure,
> {
    execute_cpu_fallback_observed(
        request,
        scratch,
        mondrian_effects::EffectProcessorObservation::default(),
        None,
    )
}

fn execute_cpu_fallback_observed(
    request: &PreviewCpuFallbackRequest,
    scratch: &mut TimelineCompositeScratch,
    mut observation: mondrian_effects::EffectProcessorObservation,
    mut source_client: Option<
        &mut super::preview_processor_sources::PreviewProcessorSourceClient<'_>,
    >,
) -> Result<
    (
        super::preview_frame_store::PreviewViewerCpuFrame,
        PreviewCpuFallbackExecutionEvidence,
        Option<TimelineRenderCacheFrame>,
    ),
    PreviewCpuFallbackFailure,
> {
    let deadline = [observation.deadline, request.execution_deadline()].into_iter().flatten().min();
    observation.deadline = deadline;
    let mut checkpoint = || request.explicit_stop();
    let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
    control.bind_observation(observation);
    if let Some(deadline) = request.start_deadline {
        control.bind_start_deadline(deadline);
    }
    control.bind_native_viewer_owner();
    if request.interactive_approximation {
        control.enable_interactive_preview();
    }
    let result = (|| {
        control
            .check()
            .map_err(|error| PreviewCpuFallbackFailure::Adapter(error.to_string()))?;
        let raster_contract = match request.output_target {
            PreviewCpuOutputTarget::Raster => Some(
                preview_raster_presentation_contract(&request.color_context)
                    .map_err(|error| PreviewCpuFallbackFailure::Adapter(error.to_string()))?,
            ),
            PreviewCpuOutputTarget::WorkingGpu => None,
        };
        scratch.reconfigure_cpu_working_set(request.cpu_working_set_grant);
        scratch.reconfigure_effect_execution(request.effect_session_config);
        scratch.bind_effect_execution_generation(request.generation);
        scratch
            .admit_cpu_active_working_set(
                request.cpu_materialization_active_bytes,
                mondrian_renderer::TimelineCpuCompositePrecision::Float32,
            )
            .map_err(|error| {
                PreviewCpuFallbackFailure::Execution(
                    mondrian_renderer::TimelineCompositeError::CpuWorkingSet(error).into(),
                )
            })?;
        let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
            request.generation,
            mondrian_effects::EffectExecutionContinuity::Discontinuous,
            deadline.map_or_else(
                || request.cancellation.clone(),
                |at| request.cancellation.with_deadline(at),
            ),
        );
        let original_node = request
            .source_work
            .as_ref()
            .map(|work| work.resolved_node(&request.elements))
            .transpose()
            .map_err(PreviewCpuFallbackFailure::Adapter)?
            .flatten();
        if original_node.is_some() && source_client.is_none() {
            return Err(PreviewCpuFallbackFailure::Adapter(
                "registered Preview lost its original source transport".into(),
            ));
        }
        let mut sources = source_client.as_deref_mut().map(|client| {
            super::preview_processor_sources::PreviewTimelineProcessorSources::new(
                client,
                original_node,
                scratch.cpu_visual_execution_lease(),
            )
        });
        let mut resolve =
            |plan: &mondrian_renderer::PreparedTimelineClipInputPlan,
             batch: &mondrian_renderer::TimelineTemporalDemandBatch,
             current: Option<&CpuColorFrame>,
             space: mondrian_core::WorkingColorSpace,
             admit: &mut dyn FnMut(
                usize,
            ) -> Result<
                (),
                mondrian_effects::EffectTemporalExecutionError,
            >,
             control: &mut mondrian_effects::EffectProcessorControl<'_>| {
                plan.prepare_available_sources(batch, current, space, admit, control)
            };
        let mut inputs = match sources.as_mut() {
            Some(sources) => {
                mondrian_renderer::TimelineProcessorInputExecution::with_sources(authority, sources)
            }
            None => {
                mondrian_renderer::TimelineProcessorInputExecution::new(authority, &mut resolve)
            }
        };
        let mut native_frames = request.native_frame_authoring.map(|authoring| {
            PreviewNativeFrameOrigins::from_authoring(authoring, ViewerOverlayWorker::CpuFallback)
        });
        let observes_placed_frames = native_frames.is_some();
        let mut observe =
            |layer: mondrian_renderer::timeline_composite::TimelineCompositeLayerFeedback<'_>| {
                if let Some(origins) = &mut native_frames
                    && let Some(projection) = OpenFxViewerLayerProjection::new(
                        [layer.sampled_extent.width(), layer.sampled_extent.height()],
                        layer.sampled_to_canvas,
                        [request.width, request.height],
                    )
                {
                    origins.observe_layer(projection, layer.receipts);
                }
            };
        let working = match &request.cached_working {
            Some(frame) => PreviewWorkingCompositeOutput {
                frame: frame.clone(),
                composite_diagnostics: TimelineCompositeDiagnostics::default(),
                input_color_diagnostics: Vec::new(),
                input_color_stage_diagnostics: RenderColorStageDiagnostics::default(),
                execution_durations: PreviewCpuExecutionDurations::default(),
            },
            None => {
                let required =
                    super::preview_auxiliary::resolved_auxiliary_working_bytes(&request.elements)?;
                super::preview_auxiliary::validate_auxiliary_working_reservation(
                    required,
                    request.auxiliary_work_reservation.as_ref(),
                )?;
                super::preview_cpu_execution::composite_resolved_preview_working_with_inputs(
                    request.width,
                    request.height,
                    &request.elements,
                    &request.color_context,
                    request.sampling,
                    scratch,
                    &mut control,
                    Some(&mut inputs),
                    observes_placed_frames.then_some(&mut observe),
                )?
            }
        };
        control
            .check()
            .map_err(|error| PreviewCpuFallbackFailure::Adapter(error.to_string()))?;
        let (
            frame,
            working_frame,
            composite_diagnostics,
            input_color_diagnostics,
            input_color_stage_diagnostics,
            color_diagnostics,
            monitor_color_diagnostics,
            color_stage_diagnostics,
            execution_durations,
        ) = match request.output_target {
            PreviewCpuOutputTarget::WorkingGpu => {
                let PreviewWorkingCompositeOutput {
                    frame,
                    composite_diagnostics,
                    input_color_diagnostics,
                    input_color_stage_diagnostics,
                    execution_durations,
                } = working;
                // The immutable Arc is shared; no raster conversion or pixel copy.
                (
                    super::preview_frame_store::PreviewViewerCpuFrame::Working(frame.clone()),
                    frame,
                    composite_diagnostics,
                    input_color_diagnostics,
                    input_color_stage_diagnostics,
                    None,
                    None,
                    RenderColorStageDiagnostics::default(),
                    execution_durations,
                )
            }
            PreviewCpuOutputTarget::Raster => {
                let Some(contract) = raster_contract else {
                    return Err(PreviewCpuFallbackFailure::Adapter(
                        "Raster output contract was not admitted".to_owned(),
                    ));
                };
                let execution = present_preview_working_with_signal_monitoring(
                    working,
                    &request.color_context,
                    request.monitoring_tap,
                    request.monitoring_settings,
                    scratch,
                )?;
                let super::preview_cpu_execution::PreviewCompositeOutput {
                    rgba,
                    working_frame,
                    composite_diagnostics,
                    input_color_diagnostics,
                    input_color_stage_diagnostics,
                    color_diagnostics,
                    monitor_color_diagnostics,
                    color_stage_diagnostics,
                    execution_durations,
                } = execution;
                let raster = PreviewRasterFrame::new(
                    preview_raster_resource_key(&request.output_key),
                    request.width,
                    request.height,
                    contract.color_space,
                    rgba,
                )
                .map_err(|error| PreviewCpuFallbackFailure::Adapter(error.to_string()))?;
                (
                    super::preview_frame_store::PreviewViewerCpuFrame::Raster(raster),
                    working_frame,
                    composite_diagnostics,
                    input_color_diagnostics,
                    input_color_stage_diagnostics,
                    Some(color_diagnostics),
                    monitor_color_diagnostics,
                    color_stage_diagnostics,
                    execution_durations,
                )
            }
        };
        control
            .check()
            .map_err(|error| PreviewCpuFallbackFailure::Adapter(error.to_string()))?;
        let render_cache_frame = request
            .render_cache_identity
            .filter(|_| {
                request.cached_working.is_none()
                    && request.output_target == PreviewCpuOutputTarget::Raster
            })
            .and_then(|identity| {
                TimelineRenderCacheFrame::new(identity, working_frame.into_rgba_f32()).ok()
            });
        let processor_feedback = control
            .take_feedback()
            .map_err(|error| PreviewCpuFallbackFailure::Adapter(error.to_string()))?;
        let native_frames =
            native_frames.and_then(|origins| origins.retain_unique(&processor_feedback));
        Ok((
            frame,
            PreviewCpuFallbackExecutionEvidence {
                composite_diagnostics,
                input_color_diagnostics,
                input_color_stage_diagnostics,
                color_diagnostics,
                monitor_color_diagnostics,
                color_stage_diagnostics,
                execution_durations,
                processor_feedback,
                native_frames,
            },
            render_cache_frame,
        ))
    })();
    match control.stop_reason() {
        Some(reason) => Err(PreviewCpuFallbackFailure::Stopped(reason)),
        None => result,
    }
}

#[cfg(test)]
pub(crate) use tests::source_job_request_with_media;

#[cfg(test)]
pub(crate) use tests::assert_native_generator_working_overlay;

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_effects::EffectFloatProcessorFactory;

    #[derive(Debug, Default)]
    pub(crate) struct SourceJobFacts {
        pub(crate) created: std::sync::atomic::AtomicUsize,
        pub(crate) dropped: std::sync::atomic::AtomicUsize,
        pub(crate) calls: std::sync::atomic::AtomicUsize,
        pub(crate) threads: std::sync::Mutex<Vec<String>>,
        pub(crate) blocked: std::sync::atomic::AtomicBool,
    }

    #[derive(Debug)]
    struct SourceJobFactory(Arc<SourceJobFacts>);
    impl EffectFloatProcessorFactory for SourceJobFactory {
        fn requires_input_service(&self) -> bool {
            true
        }
        fn alpha_contract(&self) -> mondrian_effects::EffectAlphaContract {
            mondrian_effects::EffectAlphaContract::IDENTITY
        }
        fn feedback_budget_bytes(&self) -> usize {
            if self.0.blocked.load(std::sync::atomic::Ordering::SeqCst) {
                mondrian_effects::EffectProcessorFeedbackSnapshot::maximum_retained_bytes()
            } else {
                0
            }
        }
        fn storage(
            &self,
            _: mondrian_effects::EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<mondrian_effects::EffectFloatProcessorStorage> {
            let feedback = self.feedback_budget_bytes();
            mondrian_effects::EffectFloatProcessorStorage::new(feedback, feedback)
        }
        fn prepare(
            &self,
            _: mondrian_effects::EffectFloatProcessorPreparation,
            control: &mut mondrian_effects::EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn mondrian_effects::EffectFloatProcessorInstance>>
        {
            control.check()?;
            self.0.created.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(SourceJobProcessor(self.0.clone())))
        }
    }
    #[derive(Debug)]
    struct SourceJobProcessor(Arc<SourceJobFacts>);
    impl Drop for SourceJobProcessor {
        fn drop(&mut self) {
            self.0.dropped.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    impl mondrian_effects::EffectFloatProcessorInstance for SourceJobProcessor {
        fn process(
            &mut self,
            frame: &mut mondrian_effects::EffectFloatFrame,
            params: &serde_json::Value,
            _: i64,
            control: &mut mondrian_effects::EffectProcessorControl<'_>,
            resources: &mut mondrian_effects::EffectProcessorResources<'_>,
        ) -> Result<
            Option<mondrian_effects::EffectProcessorFeedback>,
            mondrian_effects::EffectProcessorInvocationError,
        > {
            use mondrian_effects::*;
            self.0.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0
                .threads
                .lock()
                .unwrap()
                .push(thread::current().name().unwrap().to_owned());
            if self.0.blocked.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(EffectProcessorInvocationError::UserBlocked(Box::new(
                    EffectProcessorFeedback {
                        owner: mondrian_core::EffectProcessorOwnerId::new(),
                        origin: EffectProcessorExecutionOrigin::InProcess,
                        snapshot: EffectProcessorFeedbackSnapshot::new(
                            1,
                            1,
                            1,
                            Some(
                                EffectProcessorNotice::new(
                                    EffectProcessorNoticeKind::Error,
                                    "Repair the authored source parameter".into(),
                                    "source-parameter".into(),
                                )
                                .unwrap(),
                            ),
                            None,
                            vec![],
                        )
                        .unwrap(),
                    },
                )));
            }
            let time = mondrian_core::TimelineTime::new(
                params["n"].as_i64().unwrap(),
                params["d"].as_i64().unwrap(),
            )
            .unwrap()
            .checked_add(
                mondrian_core::TimelineTime::new(
                    params["offset_n"].as_i64().unwrap(),
                    params["offset_d"].as_i64().unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
            let (input, origin) = resources
                .resolve_input_f32(
                    EffectProcessorInputRequest {
                        time,
                        frame_extent: frame.extent(),
                        region: mondrian_effects::EffectProcessorInputRegion::FullFrame,
                        // Source representation is independent of the current image opacity tag.
                        format: frame
                            .format()
                            .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage),
                        sampling: frame.sampling(),
                        deadline: Instant::now() + std::time::Duration::from_secs(5),
                    },
                    0,
                    control,
                )
                .map_err(|error| {
                    let error = match error {
                        EffectTemporalExecutionError::CustomProcessor(error) => error,
                        other => EffectExecutionError::TemporalInput { source: Box::new(other) },
                    };
                    EffectProcessorInvocationError::InputFailed(Box::new(error))
                })?
                .into_image()
                .expect("fixture produces a real input image");
            assert_eq!(origin, [0, 0]);
            assert!(
                control.resolves_processor_input(),
                "same service survives upstream execution"
            );
            let pixels = input.try_into_pixels().unwrap();
            *frame = EffectFloatFrame::from_pixels(
                frame.extent(),
                frame.format(),
                frame.sampling(),
                pixels,
            )
            .unwrap();
            Ok(None)
        }
    }

    type SourceJobFixture = (
        PreviewCpuFallbackRequest,
        mondrian_renderer::TimelineRenderPlan,
        mondrian_renderer::PreparedTimelinePreviewEffectRoutes,
        Arc<SourceJobFacts>,
        std::sync::Weak<mondrian_renderer::PreparedVisualProgram>,
        mondrian_timeline::Sequence,
    );

    fn source_job_request(mixed: bool) -> SourceJobFixture {
        source_job_request_with_media(mixed, None)
    }

    pub(crate) fn source_job_request_with_media(
        mixed: bool,
        media: Option<super::super::preview_media_frame::MediaPreviewFrame>,
    ) -> SourceJobFixture {
        use mondrian_core::{AssetId, Color, FramePosition, Rational, TimelineTime};
        use mondrian_effects::*;
        use mondrian_renderer::*;
        let facts = Arc::new(SourceJobFacts::default());
        let offset = if media.is_some() {
            TimelineTime::new(-1, 1).unwrap()
        } else {
            TimelineTime::new(1, 4).unwrap()
        };
        let kind = EffectType::External(format!(
            "test.cpu-job-source.{}",
            mondrian_core::EffectId::new()
        ));
        register_effect_definition(
            EffectDefinition::new(
                kind.key(),
                "Job source",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_extension_contract(EffectExtensionContract::new("1.0"))
            .with_custom_float_processor_factory(
                Arc::new(move |_, c| {
                    Ok(Some(
                        serde_json::json!({"n":c.time.numerator(), "d":c.time.denominator(), "offset_n":offset.numerator(), "offset_d":offset.denominator()}),
                    ))
                }),
                None,
                EffectCachePolicy::Deterministic,
                Arc::new(SourceJobFactory(facts.clone())),
            ),
        )
        .unwrap();
        let mut sequence = mondrian_timeline::Sequence::new("Actual job source");
        let resolution = media
            .as_ref()
            .map_or(mondrian_core::Resolution { width: 1, height: 1 }, |frame| {
                mondrian_core::Resolution { width: frame.width(), height: frame.height() }
            });
        sequence.settings.resolution = resolution;
        sequence.settings.frame_rate = Rational::new(24, 1);
        sequence.video_tracks.clear();
        let mut clip = if let Some(frame) = &media {
            mondrian_timeline::Clip::new(
                frame.source_key().expect("frozen producer key").asset_id,
                TimelineTime::new(2, 1).unwrap(),
                TimelineTime::new(5, 1).unwrap(),
            )
            .unwrap()
        } else {
            mondrian_timeline::Clip::new_solid_color(
                AssetId::new(),
                Color { r: 0.25, g: -0.5, b: 1.25, a: 0.5 },
                TimelineTime::new(2, 1).unwrap(),
                TimelineTime::new(5, 1).unwrap(),
            )
            .unwrap()
        };
        let gain = EffectType::External(format!(
            "test.cpu-job-gain.{}",
            mondrian_core::EffectId::new()
        ));
        register_effect_definition(
            EffectDefinition::new(
                gain.key(),
                "CPU gain",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_custom_float_render_backend(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Deterministic,
                Arc::new(|frame, _, _| {
                    for pixel in frame.pixels_mut() {
                        for value in &mut pixel[..3] {
                            *value *= 2.0;
                        }
                    }
                    Ok(())
                }),
            ),
        )
        .unwrap();
        clip.add_effect_node(EffectNode::new(gain));
        clip.add_effect_node(EffectNode::new(kind));
        if mixed {
            let mut tail = EffectNode::with_defaults(EffectType::BasicCorrection);
            tail.set_static_value_by_parameter(
                &EffectType::BasicCorrection.parameter_id("master_exposure").unwrap(),
                mondrian_core::automation::PropertyValue::Float(0.25),
            )
            .unwrap();
            clip.add_effect_node(tail);
        }
        let mut track = mondrian_timeline::Track::new_video("V1");
        track.add_clip(clip).unwrap();
        sequence.video_tracks.push(track);
        let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
        let weak = Arc::downgrade(&program);
        let evaluation =
            TimelineEvaluationRequest::export(FramePosition::new(72, Rational::new(1, 24)));
        let plan = evaluate_prepared_visual_program(&program, evaluation).unwrap();
        let extent = EffectFrameExtent::new(resolution.width, resolution.height);
        let retired = mondrian_core::ExecutionCancellationToken::new();
        let owner = TimelineFrameExecutionRequest::new(
            evaluation,
            7,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            retired.clone(),
        );
        let budget =
            EffectGraphExecutionBudget::new(1024 * 1024, 1024 * 1024, 2 * 1024 * 1024, 64, 128);
        let routes = PreparedTimelinePreviewEffectRoutes::prepare(
            &plan,
            extent,
            budget,
            &mut TimelineCompositeScratch::default(),
            |_| None,
        )
        .unwrap()
        .bind_clip_processor_inputs(&program, &owner)
        .unwrap();
        retired.cancel(); // Cached semantics must not inherit a retired job's authority.
        let mut request = working_request();
        request.width = resolution.width;
        request.height = resolution.height;
        request.color_context = sequence
            .settings
            .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
            .unwrap();
        request.generation = 99;
        let element = match (&plan.elements[0], media) {
            (TimelineRenderPlanElement::SolidColor(solid), None) => {
                let input = routes
                    .processor_input_plan_for(solid.placement, &solid.effect_graph)
                    .unwrap()
                    .cloned()
                    .expect("declared source plan");
                ResolvedPreviewElement::SolidColor(TimelineSolidColorLayer {
                    color: solid.color,
                    opacity: solid.opacity,
                    blend_mode: solid.blend_mode,
                    transform: solid.transform,
                    effect_graph: solid.effect_graph.clone(),
                    frame_seed: solid.frame_seed,
                    processor_input_plan: Some(input),
                })
            }
            (TimelineRenderPlanElement::Media(layer), Some(frame)) => {
                ResolvedPreviewElement::Media {
                    frame,
                    opacity: layer.opacity,
                    blend_mode: layer.blend_mode,
                    transform: layer.transform,
                    effect_graph: layer.effect_graph.clone(),
                    frame_seed: layer.frame_seed,
                    prepared_effect_route: Some(Box::new(
                        routes.route_for(layer.placement, &layer.effect_graph).unwrap().clone(),
                    )),
                }
            }
            _ => panic!("source fixture placement"),
        };
        request.elements = Arc::from([element]);
        (request, plan, routes, facts, weak, sequence)
    }

    #[test]
    fn cpu_job_input_service_resolves_upstream_pixels_on_actual_worker_and_retires_owners() {
        use std::sync::atomic::Ordering;
        let (mut request, plan, routes, facts, weak, _) = source_job_request(false);
        drop((plan, routes));
        type Store = mondrian_playback::PreviewFrameStore<u64, Vec<u8>, u64, Vec<u8>, (), String>;
        let mut store = Store::new(mondrian_playback::PreviewFrameStoreConfig::default());
        request.working_reservation =
            Some(store.reserve_viewer_work(64).expect("actual output allocation grant"));
        let worker = PreviewCpuFallbackTask::new(PreviewWorkNotifier::default()).unwrap();
        assert_eq!(
            worker.submit(request),
            PreviewCpuFallbackSubmission::Scheduled
        );
        let result = worker
            .results
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let ready = match result {
            PreviewCpuFallbackResult::Ready(ready) => ready,
            PreviewCpuFallbackResult::Failed(failed) => {
                panic!("source job failed: {}", failed.reason)
            }
            _ => panic!("unexpected source job notification"),
        };
        assert_eq!(ready.generation, 99);
        let super::super::preview_frame_store::PreviewViewerCpuFrame::Working(frame) = &ready.frame
        else {
            panic!("working pixels")
        };
        assert_eq!(frame.rgba_f32().data, [[0.5, -1.0, 2.5, 0.5]]);
        drop(ready);
        assert!(matches!(
            worker.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        ));
        assert_eq!(facts.calls.load(Ordering::SeqCst), 1, "no processor replay");
        assert_eq!(facts.created.load(Ordering::SeqCst), 1);
        assert_eq!(facts.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(
            *facts.threads.lock().unwrap(),
            ["mondrian-preview-cpu-fallback"]
        );
        assert!(
            weak.upgrade().is_none(),
            "factory must not capture its prepared program"
        );
    }

    #[test]
    fn cpu_job_input_service_cancellation_prevents_processor_creation() {
        use std::sync::atomic::Ordering;
        let (request, _, _, facts, _, _) = source_job_request(false);
        request.cancellation.cancel();
        assert!(execute_cpu_fallback(&request, &mut TimelineCompositeScratch::default()).is_err());
        assert_eq!(facts.created.load(Ordering::SeqCst), 0);
        assert_eq!(facts.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn canceled_cpu_job_reports_settlement_after_releasing_its_working_lease() {
        let request = working_request();
        request.cancellation.cancel();
        assert_cpu_stop_after_releasing_lease(
            request,
            mondrian_effects::EffectProcessorStopReason::Canceled,
        );
    }

    #[test]
    fn expired_cpu_job_reports_its_deadline_after_releasing_its_working_lease() {
        use mondrian_effects::EffectProcessorStopReason;
        let mut expired = working_request();
        expired.cancellation = expired.cancellation.with_deadline(Instant::now());
        assert_cpu_stop_after_releasing_lease(expired, EffectProcessorStopReason::DeadlineExpired);

        let mut canceled = working_request();
        canceled.cancellation = canceled.cancellation.with_deadline(Instant::now());
        canceled.cancellation.cancel();
        assert_cpu_stop_after_releasing_lease(canceled, EffectProcessorStopReason::Canceled);
    }

    #[test]
    fn late_cpu_failure_is_settled_as_expiry() {
        use mondrian_effects::EffectProcessorStopReason;

        let mut request = working_request();
        let failure = || Err::<(), _>(PreviewCpuFallbackFailure::Adapter("render failure".into()));
        assert!(matches!(
            classify_cpu_fallback_terminal(&request, failure()),
            Err(PreviewCpuFallbackFailure::Adapter(reason)) if reason == "render failure"
        ));

        request.cancellation = request.cancellation.with_deadline(Instant::now());
        assert!(matches!(
            classify_cpu_fallback_terminal(&request, failure()),
            Err(PreviewCpuFallbackFailure::Stopped(
                EffectProcessorStopReason::DeadlineExpired
            ))
        ));
    }

    fn assert_cpu_stop_after_releasing_lease(
        mut request: PreviewCpuFallbackRequest,
        reason: mondrian_effects::EffectProcessorStopReason,
    ) {
        let output_key = request.output_key.clone();
        type Store = mondrian_playback::PreviewFrameStore<u64, Vec<u8>, u64, Vec<u8>, (), String>;
        let mut store = Store::new(mondrian_playback::PreviewFrameStoreConfig::default());
        request.working_reservation = Some(store.reserve_viewer_work(64).unwrap());
        let worker = PreviewCpuFallbackTask::new(PreviewWorkNotifier::default()).unwrap();
        assert_eq!(
            worker.submit(request),
            PreviewCpuFallbackSubmission::Scheduled
        );
        let result =
            worker.results.as_ref().unwrap().recv_timeout(std::time::Duration::from_secs(5));
        let Ok(PreviewCpuFallbackResult::Stopped(stopped)) = result else {
            panic!("stopped work must report settlement to the Preview coordinator");
        };
        assert_eq!(stopped.output_key, output_key);
        assert_eq!(stopped.reason, reason);
        assert_eq!(store.diagnostics().viewer_aggregate_reserved_bytes, 0);
        assert!(matches!(
            worker.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        ));
    }

    #[test]
    fn cpu_job_input_service_resolves_on_broker_worker_without_completing_gpu_lease() {
        use super::super::preview_visual_execution_task::*;
        use mondrian_playback::{
            FrameWorkClass, FrameWorkPriority, FrameWorkSubmission, MonotonicRuntimeClock,
            MonotonicTimestamp,
        };
        use mondrian_renderer::*;
        use std::sync::atomic::Ordering;
        #[derive(Clone)]
        struct Clock;
        impl MonotonicRuntimeClock for Clock {
            fn now(&self) -> MonotonicTimestamp {
                MonotonicTimestamp::ZERO
            }
        }
        let (request, plan, routes, facts, weak, _) = source_job_request(true);
        let TimelineRenderPlanElement::SolidColor(solid) = &plan.elements[0] else {
            panic!("solid")
        };
        let route = routes
            .route_for(solid.placement, &solid.effect_graph)
            .unwrap()
            .heterogeneous()
            .expect("actual mixed path")
            .clone();
        let grant = HeterogeneousCpuPrefixBatchGrant::new(
            request.effect_session_config,
            route.graph_budget(),
            1,
            1024 * 1024,
        );
        let item = HeterogeneousCpuPrefixBatchItem::new_solid_color(
            42,
            route,
            request.sampling,
            solid.color,
            request.color_context.working_color_space(),
            solid.frame_seed,
        );
        let epoch = request.epoch;
        let generation = request.generation;
        let payload = VisualExecutionTaskPayload::heterogeneous_cpu_prefix_batch(
            epoch,
            HeterogeneousCpuPrefixBatchRequest::new(grant, vec![item]),
            HeterogeneousGpuResourceGrant::new(1024 * 1024, 1024 * 1024, 64, 0),
            Vec::new(),
        );
        drop((request, plan, routes));
        let worker = VisualExecutionTask::new(Clock, VisualExecutionTaskConfig::default()).unwrap();
        assert!(matches!(
            worker.submit(VisualExecutionAdmission::new(
                VisualExecutionTaskKey::from_complete_semantic_fingerprint([172; 32]),
                generation,
                FrameWorkPriority::Current,
                FrameWorkClass::Playback,
                None,
                None,
                payload,
            )),
            FrameWorkSubmission::Queued { .. }
        ));
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let ready = loop {
            match worker.try_poll() {
                VisualExecutionTaskPoll::Result(result) => {
                    let VisualExecutionTaskResult::PrefixReady(ready) = *result else {
                        panic!("mixed source failed")
                    };
                    break ready;
                }
                VisualExecutionTaskPoll::Empty => {
                    assert!(Instant::now() < deadline);
                    thread::sleep(std::time::Duration::from_millis(1));
                }
                VisualExecutionTaskPoll::Disconnected => panic!("worker disconnected"),
            }
        };
        assert_eq!(ready.generation(), generation);
        assert_eq!(
            worker.diagnostics().in_flight_completed,
            0,
            "CPU completion is not GPU completion"
        );
        let (output, lease) = ready.into_parts();
        let (output, _, _) = output.into_heterogeneous_cpu_prefix_batch();
        let completion = &output.completions()[0];
        assert_eq!(completion.address(), 42);
        assert_eq!(
            completion.completion().boundary_values()[0].cpu_frame().unwrap().pixels(),
            [[0.5, -1.0, 2.5, 0.5]]
        );
        drop(output);
        assert!(lease.finalize_gpu(true).may_publish_current());
        assert!(matches!(
            worker.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        ));
        assert_eq!(facts.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            facts.created.load(Ordering::SeqCst),
            facts.dropped.load(Ordering::SeqCst)
        );
        assert_eq!(facts.threads.lock().unwrap().len(), 1);
        assert!(weak.upgrade().is_none());
    }

    fn working_request() -> PreviewCpuFallbackRequest {
        let sequence = mondrian_timeline::Sequence::new("CPU working output");
        PreviewCpuFallbackRequest {
            start_deadline: None,
            source_work: None,
            native_frame_authoring: None,
            viewer_edit_confirmation: None,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            attempt: None,
            working_reservation: None,
            auxiliary_work_reservation: None,
            output_target: PreviewCpuOutputTarget::WorkingGpu,
            interactive_approximation: false,
            native_gui_work: None,
            cancellation: mondrian_core::ExecutionCancellationToken::new(),
            cpu_materialization_active_bytes: 16 * 16,
            cpu_working_set_grant: mondrian_renderer::TimelineCpuWorkingSetGrant {
                max_active_bytes: 1024 * 1024,
                max_retained_scratch_bytes: 1024 * 1024,
            },
            effect_session_config: mondrian_effects::EffectExecutionSessionConfig::uncached(
                1024 * 1024,
            ),
            generation: 1,
            epoch: mondrian_playback::PlaybackEngine::new(sequence.time_base(), Default::default())
                .expect("engine")
                .snapshot()
                .epoch,
            output_key: PreviewOutputKey::new(
                sequence.id,
                1,
                1,
                super::super::preview_execution::PreviewSemanticIdentityBuilder::new(
                    b"working-output",
                )
                .finish_identity(),
            ),
            width: 1,
            height: 1,
            elements: Arc::from([]),
            color_context: sequence
                .settings
                .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
                .expect("context"),
            render_cache_identity: None,
            cached_working: None,
            monitoring_tap: Default::default(),
            monitoring_settings: Default::default(),
        }
    }

    pub(crate) fn assert_native_generator_working_overlay(
        mut layer: mondrian_renderer::TimelineSolidColorLayer,
        occurrence: mondrian_effects::EffectProcessorOccurrenceId,
        size: u32,
        engine: mondrian_core::ColorEngine,
    ) {
        use mondrian_ui_core::types::Rect;
        use mondrian_ui_widgets::{ViewerExternalTexturePresentation, ViewerPresentationGeometry};

        let mut sequence = mondrian_timeline::Sequence::new("Native Viewer worker");
        sequence.settings.color.working_color_space =
            engine.pinned_working_space().expect("packaged working space");
        let mut request = working_request();
        request.color_context = sequence
            .settings
            .root_program_color_context(&mondrian_core::ProjectColorEnvironment::new(engine))
            .unwrap();
        let mut state = crate::app::AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_project_path(std::path::PathBuf::from("native-viewer-worker.mdp"));
        state.test_advance_project_generation();
        request.native_frame_authoring = Some(
            NativeFrameAuthoring::from_snapshot(&state.preview_execution_snapshot(Instant::now()))
                .expect("active authoring snapshot"),
        );
        request.width = size;
        request.height = size;
        layer.transform = [1.0, 0.0, 2.0, 0.0, 1.0, 3.0];
        request.elements = Arc::from([ResolvedPreviewElement::SolidColor(layer)]);
        let budget = 64 * 1024 * 1024;
        request.effect_session_config = mondrian_effects::EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: budget,
            ..mondrian_effects::EffectExecutionSessionConfig::uncached(budget)
        };
        let mut store = super::super::preview_frame_store::PreviewFrameStoreAdapter::default();
        request.working_reservation = Some(
            store
                .reserve_working_result((size * size) as usize * std::mem::size_of::<[f32; 4]>())
                .expect("actual working frame budget"),
        );
        let generation = request.generation;
        let worker = PreviewCpuFallbackTask::new(PreviewWorkNotifier::default()).unwrap();
        assert_eq!(
            worker.submit(request),
            PreviewCpuFallbackSubmission::Scheduled
        );
        let ready = match worker
            .results
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("native working frame")
        {
            PreviewCpuFallbackResult::Ready(ready) => ready,
            PreviewCpuFallbackResult::Failed(failed) => panic!("{}", failed.reason),
            _ => panic!("expected a completed native frame"),
        };
        let super::super::preview_frame_store::PreviewViewerCpuFrame::Working(frame) = &ready.frame
        else {
            panic!("expected Float32 canvas")
        };
        assert_eq!(frame.rgba_f32().data[0], [0.0; 4]);
        assert_eq!(
            frame.rgba_f32().data[(size * 3 + 2) as usize],
            [0.125, 0.25, 0.5, 1.0]
        );
        let origin = ready.execution.native_frames.as_ref().expect("placed frame");
        let frame = origin.for_test(occurrence).expect("native origin from scalar worker");
        assert_eq!(frame.worker(), ViewerOverlayWorker::CpuFallback);
        let viewport = Rect::new(0.0, 0.0, size as f32, size as f32);
        let presentation = ViewerPresentationGeometry {
            canvas_rect: viewport,
            visible_rect: viewport,
            presentation: ViewerExternalTexturePresentation::full_frame(size, size).unwrap(),
        };
        assert_eq!(
            frame.projection().unwrap().map_sampled_point([0.0, 0.0], presentation),
            Some([2.0, 3.0])
        );
        let binding = ViewerOverlayBinding {
            occurrence,
            frame,
            presentation,
            pixels_per_point: 1.0,
            texture_key: "native-cpu-working".into(),
            palette: [[0.5, 0.5, 0.5, 1.0]; 7],
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(4);
        assert!(worker.submit_overlay_draw(generation, binding.clone()));
        let draw = loop {
            if let Some(draw) = worker.take_overlay_draw(generation, &binding) {
                break draw;
            }
            assert!(
                Instant::now() < deadline,
                "the raster owner must finish its Draw"
            );
            thread::sleep(std::time::Duration::from_millis(1));
        };
        assert!(matches!(
            draw.completion.result,
            crate::openfx_host::OverlayResult::Drawn { .. }
        ));
        assert!(draw.projection.is_some());
        assert!(matches!(
            worker.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        ));
    }

    #[test]
    fn auxiliary_cpu_worker_preserves_typed_blockers_and_releases_temporary_charges() {
        use crate::app::preview_auxiliary::tests::asset_fixture;
        use crate::app::preview_auxiliary::{
            reserve_auxiliary_working_set, resolved_auxiliary_working_bytes,
        };
        use crate::app::preview_frame_store::{
            PreviewFrameStoreAdapter, PreviewFrameStoreAdapterConfig,
        };
        use crate::app::preview_timeline_execution::auxiliary_tests::{
            auxiliary_matte_sequence, resolve_auxiliary_fixture,
        };
        use crate::app::preview_unavailability::{
            PreviewOutputStage, PreviewUnavailabilityDisposition,
        };
        let (_root, asset) = asset_fixture(Some(std::time::Duration::from_secs(2)));
        let sequence = auxiliary_matte_sequence(asset.id);
        let resolved = resolve_auxiliary_fixture(&sequence, &asset);
        let required = resolved_auxiliary_working_bytes(&resolved.plan.elements).unwrap();
        let elements: Arc<[ResolvedPreviewElement]> = resolved.plan.elements.into();
        let make_request = || {
            let mut request = working_request();
            request.width = 3;
            request.height = 1;
            request.output_key = resolved.plan.cache_key.clone();
            request.elements = Arc::clone(&elements);
            request.color_context = resolved.plan.color_context.clone();
            request.sampling = resolved.plan.sampling;
            request.cpu_materialization_active_bytes =
                resolved.plan.cpu_materialization_active_bytes;
            request
        };
        let worker = PreviewCpuFallbackTask::new(PreviewWorkNotifier::default()).unwrap();
        assert!(matches!(
            worker.submit(make_request()),
            PreviewCpuFallbackSubmission::Scheduled
        ));
        let refusal = worker
            .results
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let PreviewCpuFallbackResult::Failed(refusal) = refusal else {
            panic!("unfunded auxiliary pixels must fail before execution");
        };
        assert_eq!(
            refusal.unavailability.disposition(),
            PreviewUnavailabilityDisposition::Blocked
        );
        assert_eq!(
            refusal.unavailability.stage(),
            PreviewOutputStage::InputAdaptation
        );
        assert!(
            refusal.blocked.is_none(),
            "resource admission never forges a processor receipt"
        );
        drop(refusal);
        let mut store = PreviewFrameStoreAdapter::new(PreviewFrameStoreAdapterConfig {
            viewer_byte_budget: required + 48,
            ..Default::default()
        });
        let mut funded = make_request();
        funded.auxiliary_work_reservation =
            reserve_auxiliary_working_set(&mut store, required).unwrap();
        funded.working_reservation = store.reserve_working_result(48);
        assert!(matches!(
            worker.submit(funded),
            PreviewCpuFallbackSubmission::Scheduled
        ));
        let ready = worker
            .results
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let PreviewCpuFallbackResult::Ready(ready) = ready else {
            panic!("funded auxiliary pixels must reach a working result");
        };
        assert!(matches!(
            worker.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        ));
        assert_eq!(
            store.diagnostics().viewer_aggregate_reserved_bytes,
            48,
            "temporary preparation charges retire separately from the published output"
        );
        let crate::app::preview_frame_store::PreviewViewerCpuFrame::Working(frame) = &ready.frame
        else {
            panic!("working output");
        };
        assert_eq!(frame.rgba_f32().data.len(), 3);
        assert!((frame.rgba_f32().data[0][0] - 0.25).abs() < 1e-6);
        drop(ready);
        assert_eq!(store.diagnostics().viewer_aggregate_reserved_bytes, 0);
    }

    #[test]
    fn cpu_working_completion_preserves_hdr_alpha_and_skips_display_conversion() {
        let mut request = working_request();
        let original = CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            width: 1,
            height: 1,
            data: vec![[-0.5, 3.0, 0.8, 0.5]],
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            color_space: request.color_context.working_color_space(),
        });
        request.cached_working = Some(original.clone());
        let mut scratch = TimelineCompositeScratch::default();
        let (frame, evidence, cache) =
            execute_cpu_fallback(&request, &mut scratch).expect("working completion");
        let super::super::preview_frame_store::PreviewViewerCpuFrame::Working(frame) = frame else {
            panic!("working output was converted to a display raster");
        };
        assert!(frame.shares_storage_with(&original));
        assert_eq!(frame.descriptor(), original.descriptor());
        assert_eq!(frame.rgba_f32().data, [[-0.5, 3.0, 0.8, 0.5]]);
        assert_eq!(evidence.color_diagnostics, None);
        assert_eq!(
            evidence.color_stage_diagnostics,
            RenderColorStageDiagnostics::default()
        );
        assert_eq!(evidence.execution_durations.cpu_output_boundary_us, 0);
        assert!(cache.is_none());
        request.cancellation.cancel();
        assert!(execute_cpu_fallback(&request, &mut scratch).is_err());
    }

    #[test]
    fn cpu_working_adjustment_uses_the_complete_shared_compositor() {
        let mut request = working_request();
        let identity = mondrian_effects::compile_reference_render_graph(
            mondrian_effects::EffectGraphBuilderState::new().finish(),
        )
        .expect("identity");
        let mut graph = mondrian_effects::EffectGraphBuilderState::new();
        graph.append_unary(mondrian_effects::EffectRenderOp::GaussianBlur { radius: 1.0 });
        let blur = mondrian_effects::compile_reference_render_graph(graph.finish())
            .expect("CPU adjustment");
        request.elements = Arc::from([
            ResolvedPreviewElement::SolidColor(mondrian_renderer::TimelineSolidColorLayer {
                color: mondrian_core::types::Color { r: -0.5, g: 3.0, b: 0.8, a: 0.5 },
                opacity: 1.0,
                blend_mode: mondrian_core::types::BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_graph: identity,
                frame_seed: 0,

                processor_input_plan: None,
            }),
            ResolvedPreviewElement::Adjustment(mondrian_renderer::TimelineAdjustmentLayer {
                processor_input_plan: None,
                effect_graph: blur,
                opacity: 0.4,
                blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                frame_seed: 0,
            }),
        ]);
        let (frame, evidence, _) =
            execute_cpu_fallback(&request, &mut TimelineCompositeScratch::default())
                .expect("whole CPU composition");
        let super::super::preview_frame_store::PreviewViewerCpuFrame::Working(frame) = frame else {
            panic!("CPU adjustment was displayed through a fixed raster");
        };
        assert_eq!(frame.rgba_f32().data.len(), 1);
        assert_eq!(
            frame.descriptor().alpha,
            mondrian_core::ColorFrameAlpha::StraightCoverage
        );
        // A normalized blur of one constant pixel changes neither its associated
        // RGB nor coverage. Blending that unchanged adjustment also preserves it.
        let coverage = 0.5_f32;
        let associated = [-0.5_f32, 3.0, 0.8].map(|channel| channel * coverage);
        let expected = [
            associated[0] / coverage,
            associated[1] / coverage,
            associated[2] / coverage,
            coverage,
        ];
        for (actual, expected) in frame.rgba_f32().data[0].into_iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 1e-6,
                "actual={actual} expected={expected}"
            );
        }
        assert!(evidence.composite_diagnostics.float_linear_composites > 0);
        assert_eq!(evidence.composite_diagnostics.legacy_rgba8_composites, 0);
        assert_eq!(evidence.execution_durations.cpu_output_boundary_us, 0);
    }

    #[test]
    fn cpu_materialization_worker_installs_owner_grant_before_allocating() {
        let sequence = mondrian_timeline::Sequence::new("CPU root admission");
        let grant = mondrian_renderer::TimelineCpuWorkingSetGrant {
            max_active_bytes: 512 * 1024 * 1024,
            max_retained_scratch_bytes: 0,
        };
        let mut request = PreviewCpuFallbackRequest {
            start_deadline: None,
            source_work: None,
            native_frame_authoring: None,
            viewer_edit_confirmation: None,
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            attempt: None,
            working_reservation: None,
            auxiliary_work_reservation: None,
            output_target: PreviewCpuOutputTarget::Raster,
            interactive_approximation: false,
            native_gui_work: None,
            cancellation: mondrian_core::ExecutionCancellationToken::new(),
            cpu_materialization_active_bytes: 663_552_000,
            cpu_working_set_grant: grant,
            effect_session_config: mondrian_effects::EffectExecutionSessionConfig::uncached(
                128 * 1024 * 1024,
            ),
            generation: 1,
            epoch: mondrian_playback::PlaybackEngine::new(sequence.time_base(), Default::default())
                .expect("engine")
                .snapshot()
                .epoch,
            output_key: PreviewOutputKey::new(
                sequence.id,
                3840,
                2160,
                super::super::preview_execution::PreviewSemanticIdentityBuilder::new(
                    b"cpu-grant-test",
                )
                .finish_identity(),
            ),
            width: 3840,
            height: 2160,
            elements: Arc::from([]),
            color_context: sequence
                .settings
                .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
                .expect("context"),
            render_cache_identity: None,
            cached_working: None,
            monitoring_tap: Default::default(),
            monitoring_settings: Default::default(),
        };
        let mut scratch = TimelineCompositeScratch::default();
        let initial_grant = scratch.cpu_working_set_diagnostics().grant;
        request.cancellation.cancel();
        assert!(execute_cpu_fallback(&request, &mut scratch).is_err());
        assert_eq!(scratch.cpu_working_set_diagnostics().grant, initial_grant);
        assert_eq!(
            scratch.cpu_working_set_diagnostics().retained_scratch_bytes,
            0
        );
        request.cancellation = mondrian_core::ExecutionCancellationToken::new();

        let error = match execute_cpu_fallback(&request, &mut scratch) {
            Err(error) => error,
            Ok(_) => panic!("unfunded CPU root executed"),
        };
        assert!(
            error.to_string().contains("663552000") && error.to_string().contains("536870912"),
            "{error}"
        );
        assert_eq!(scratch.cpu_working_set_diagnostics().grant, grant);
        assert_eq!(
            scratch.effect_execution_diagnostics().max_working_bytes,
            request.effect_session_config.max_working_bytes
        );
        assert_eq!(scratch.effect_execution_diagnostics().max_cache_bytes, 0);
        assert_eq!(
            scratch.effect_execution_diagnostics().generation,
            Some(request.generation)
        );
        assert_eq!(
            scratch.cpu_working_set_diagnostics().retained_scratch_bytes,
            0
        );
    }

    #[test]
    fn cpu_raster_contract_refuses_before_processor_and_scratch_mutation() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        static NEXT_TYPE: AtomicU64 = AtomicU64::new(1);
        let effect_type = mondrian_effects::EffectType::External(format!(
            "test.preview.raster-preflight.{}",
            NEXT_TYPE.fetch_add(1, Ordering::Relaxed)
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let observed_calls = Arc::clone(&calls);
        mondrian_effects::register_effect_definition(
            mondrian_effects::EffectDefinition::new(
                effect_type.key(),
                "Raster preflight",
                Default::default(),
                mondrian_effects::EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(mondrian_effects::EffectExecutionContract {
                execution_modes: mondrian_effects::EffectExecutionModes::CPU_F32,
                determinism: mondrian_effects::EffectDeterminism::Nondeterministic,
                state_model: mondrian_effects::EffectStateModel::Stateless,
                temporal_input: mondrian_effects::EffectTemporalInputExtent::CURRENT_FRAME,
                roi_propagation: mondrian_effects::EffectRoiPropagation::UnknownRequiresFullFrame,
                resource_lifetime: mondrian_effects::EffectResourceLifetime::Frame,
                topology: mondrian_effects::EffectGraphTopology::LinearChain,
            })
            .with_custom_float_render_backend(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                mondrian_effects::EffectCachePolicy::Uncacheable,
                Arc::new(move |_, _, _| {
                    observed_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ),
        )
        .expect("actual custom processor");
        let mut request = working_request();
        let sequence = mondrian_timeline::Sequence::new("nested working-only output");
        request.color_context = sequence
            .settings
            .nested_render_color_context(
                &request.color_context,
                mondrian_timeline::sequence::NestedColorProcessing::ForceParentWorkingSpace,
            )
            .expect("actual nested context");
        assert!(preview_raster_presentation_contract(&request.color_context).is_err());
        let graph = mondrian_effects::PreparedEffectProgram::prepare(
            &[mondrian_effects::EffectNode::new(effect_type)],
            &[],
            request.color_context.working_color_space(),
        )
        .expect("actual prepared effect")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("actual graph");
        request.output_target = PreviewCpuOutputTarget::Raster;
        request.elements = Arc::from([ResolvedPreviewElement::Adjustment(
            mondrian_renderer::TimelineAdjustmentLayer {
                processor_input_plan: None,
                effect_graph: graph,
                opacity: 1.0,
                blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                frame_seed: 0,
            },
        )]);
        let mut scratch = TimelineCompositeScratch::default();
        let original = scratch.cpu_working_set_diagnostics();
        assert!(execute_cpu_fallback(&request, &mut scratch).is_err());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "unsupported raster must not enter a processor"
        );
        assert_eq!(
            scratch.cpu_working_set_diagnostics(),
            original,
            "preflight refusal must not mutate scratch admission"
        );
    }
}
