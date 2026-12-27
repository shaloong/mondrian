//! Preview media decode worker and cooperative-cancellation implementation.
//!
//! This App Module owns codec execution, cooperative cancellation observation,
//! result publication, and bounded worker shutdown. Window and Headless
//! Adapters may consume its results, but neither owns an alternate decode loop.

use std::any::Any;
use std::hash::Hash;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mondrian_core::MondrianError;
use mondrian_media::{
    decode_preview_frame_cancellable, DecodedGpuFrameHandleKind, DecodedRgbaFrameContract,
    DecodedVideoSampling, DecodedVideoSurfaceFormat, HwAccelDeviceSelector,
    PreviewDecodeAccessMode, PreviewDecodeAdaptiveHints, PreviewDecodeCancellation,
    PreviewDecodeDiagnostics, PreviewDecodeExecutionPath, PreviewDecodeKey, PreviewDecodeOutcome,
    PreviewDecodeRequest, PreviewDecodeSessionContext, PreviewDecodeSessionContextBootstrap,
    PreviewDecodeSessionFamily, PreviewHardwareDecodeRequest,
};
use mondrian_playback::{FrameDemandIdentity, FrameExecutionId};
use mondrian_renderer::{
    color::RenderColorStageDiagnostics, prepare_decoded_cpu_source_frame,
    RenderColorTransformDiagnostics,
};

use super::preview_access_mode::{
    media_preview_cancel_reason_from_execution, media_preview_queued_expiration_reason,
    MediaPreviewCancelReason, MediaPreviewJob, MediaPreviewJobQueueReceive,
    MediaPreviewJobQueueReceiver, MediaPreviewJobQueueWait, MediaPreviewKey,
    MediaPreviewRequestPriority, MediaPreviewScheduler, MediaPreviewWorkerLane,
    MEDIA_PREVIEW_DECODE_SESSION_IDLE_TIMEOUT,
};
use super::preview_decode_residency::PreviewDecodeResidencyCoordinator;
use super::preview_execution::{
    PreviewDecodeExecutionSummary, PreviewSemanticIdentity, PreviewSemanticIdentityBuilder,
};
use super::preview_media_frame::{
    MediaPreviewCpuYuvSourceFrame, MediaPreviewFrame, MediaPreviewGpuSourceFrame,
    MediaPreviewNativeSourceFrame,
};
use super::preview_scheduler_policy::{
    preview_decode_presentation_quality, MediaPreviewFailureReason,
};
use super::preview_work_notification::PreviewWorkNotifier;

const MEDIA_PREVIEW_LIFECYCLE_POLL_INTERVAL: Duration = Duration::from_micros(250);
const MEDIA_PREVIEW_CANCELLATION_OBSERVER_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const MEDIA_PREVIEW_WORKER_PANIC_ERROR_MAX_BYTES: usize = 512;
const MEDIA_PREVIEW_WORKER_PANIC_TRUNCATION_SUFFIX: &str = "...[truncated]";

type MediaPreviewCancelProbe = Box<dyn Fn() -> bool + Send + Sync + 'static>;

enum MediaPreviewCancellationObserverCommand {
    Observe(MediaPreviewCancellationObserverRequest),
    Shutdown,
}

struct MediaPreviewCancellationObserverRequest {
    execution_id: FrameExecutionId,
    priority: MediaPreviewRequestPriority,
    access_mode: PreviewDecodeAccessMode,
    observation: MediaPreviewCancelObservationHandle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaPreviewCancellationObserverTerminal {
    Canceled,
    Completed,
    Missing,
    Failed,
}

#[derive(Debug, Clone, Copy)]
struct MediaPreviewCancellationObserverResponse {
    execution_id: FrameExecutionId,
    terminal: MediaPreviewCancellationObserverTerminal,
}

#[derive(Clone)]
struct MediaPreviewCancelObservationHandle {
    observation: Arc<Mutex<MediaPreviewCancelObservation>>,
}

impl MediaPreviewCancelObservationHandle {
    fn new() -> Self {
        Self {
            observation: Arc::new(Mutex::new(MediaPreviewCancelObservation::default())),
        }
    }

    fn is_canceled(&self) -> bool {
        lock_media_preview_cancel_observation(&self.observation).reason.is_some()
    }

    fn snapshot(&self) -> MediaPreviewCancelObservation {
        *lock_media_preview_cancel_observation(&self.observation)
    }

    fn freeze(
        &self,
        evidence: mondrian_playback::FrameExecutionCancellationEvidence,
        priority: MediaPreviewRequestPriority,
        access_mode: PreviewDecodeAccessMode,
    ) {
        let mut observation = lock_media_preview_cancel_observation(&self.observation);
        if observation.reason.is_some() {
            return;
        }
        observation.reason = Some(media_preview_cancel_reason_from_execution(
            evidence.cancellation,
            priority,
            access_mode,
        ));
        observation.logical_cancellation_observed = Some(LogicalCancellationObserved {
            execution_elapsed_us: app_duration_us(evidence.execution_age),
            request_elapsed_us: evidence.cancellation.request_age().map(app_duration_us),
        });
    }
}

struct MediaPreviewCancellationObserver {
    commands: mpsc::SyncSender<MediaPreviewCancellationObserverCommand>,
    responses: mpsc::Receiver<MediaPreviewCancellationObserverResponse>,
    worker: Option<JoinHandle<()>>,
}

impl MediaPreviewCancellationObserver {
    fn start(
        lane: MediaPreviewWorkerLane,
        scheduler: MediaPreviewScheduler,
    ) -> std::io::Result<Self> {
        let (commands, command_receiver) = mpsc::sync_channel(1);
        let (response_sender, responses) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(format!("mondrian-preview-cancel-observer-{lane:?}"))
            .spawn(move || {
                media_preview_cancellation_observer(scheduler, command_receiver, response_sender)
            })?;
        Ok(Self { commands, responses, worker: Some(worker) })
    }

    fn observe(
        &self,
        execution_id: FrameExecutionId,
        priority: MediaPreviewRequestPriority,
        access_mode: PreviewDecodeAccessMode,
    ) -> Result<MediaPreviewCancelObservationHandle, ()> {
        let observation = MediaPreviewCancelObservationHandle::new();
        self.commands
            .send(MediaPreviewCancellationObserverCommand::Observe(
                MediaPreviewCancellationObserverRequest {
                    execution_id,
                    priority,
                    access_mode,
                    observation: observation.clone(),
                },
            ))
            .map_err(|_| ())?;
        Ok(observation)
    }

    fn finish(
        &self,
        execution_id: FrameExecutionId,
    ) -> Result<MediaPreviewCancellationObserverTerminal, ()> {
        let response = self.responses.recv().map_err(|_| ())?;
        if response.execution_id != execution_id {
            return Err(());
        }
        Ok(response.terminal)
    }

    fn shutdown_and_join(&mut self) {
        let _ = self.commands.send(MediaPreviewCancellationObserverCommand::Shutdown);
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::warn!("Preview media cancellation observer panicked during shutdown");
        }
    }
}

impl Drop for MediaPreviewCancellationObserver {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

fn media_preview_cancellation_observer(
    scheduler: MediaPreviewScheduler,
    commands: mpsc::Receiver<MediaPreviewCancellationObserverCommand>,
    responses: mpsc::SyncSender<MediaPreviewCancellationObserverResponse>,
) {
    while let Ok(command) = commands.recv() {
        let MediaPreviewCancellationObserverCommand::Observe(request) = command else {
            break;
        };
        let terminal = catch_unwind(AssertUnwindSafe(|| {
            scheduler.wait_for_execution_terminal_state(
                request.execution_id,
                MEDIA_PREVIEW_CANCELLATION_OBSERVER_WAIT,
            )
        }))
        .map_or(
            MediaPreviewCancellationObserverTerminal::Failed,
            |status| match status {
                mondrian_playback::FrameExecutionWaitStatus::Canceled(evidence) => {
                    request.observation.freeze(evidence, request.priority, request.access_mode);
                    MediaPreviewCancellationObserverTerminal::Canceled
                }
                mondrian_playback::FrameExecutionWaitStatus::Completed => {
                    MediaPreviewCancellationObserverTerminal::Completed
                }
                mondrian_playback::FrameExecutionWaitStatus::Missing => {
                    MediaPreviewCancellationObserverTerminal::Missing
                }
                mondrian_playback::FrameExecutionWaitStatus::Timeout => {
                    MediaPreviewCancellationObserverTerminal::Failed
                }
            },
        );
        if responses
            .send(MediaPreviewCancellationObserverResponse {
                execution_id: request.execution_id,
                terminal,
            })
            .is_err()
        {
            break;
        }
    }
}

/// Terminal or presentable result published by one Preview media task.
#[derive(Debug)]
pub(crate) struct MediaPreviewResult {
    pub(crate) key: MediaPreviewKey,
    pub(crate) frame: Option<MediaPreviewFrame>,
    pub(crate) error: Option<String>,
    pub(crate) failure_reason: Option<MediaPreviewFailureReason>,
    pub(crate) generation: u64,
    pub(crate) priority: MediaPreviewRequestPriority,
    pub(crate) access_mode: PreviewDecodeAccessMode,
    pub(crate) queue_disposition: MediaPreviewQueueDisposition,
    pub(crate) queue_wait_us: u64,
    /// Worker wake/dispatch latency after the owning lane became runnable.
    pub(crate) dispatch_wait_us: u64,
    pub(crate) decode_elapsed_us: u64,
    pub(crate) deadline_at: Option<Instant>,
    pub(crate) logical_cancellation_observed: Option<LogicalCancellationObserved>,
    pub(crate) canceled: bool,
    pub(crate) cancellation_phase: Option<MediaPreviewCancellationPhase>,
    pub(crate) cancel_reason: Option<MediaPreviewCancelReason>,
    pub(crate) concrete_media_checkpoint: Option<PreviewDecodeCancellation>,
    pub(crate) decode_diagnostics: Option<PreviewDecodeDiagnostics>,
    pub(crate) color_diagnostics: Option<RenderColorTransformDiagnostics>,
    pub(crate) color_stage_diagnostics: Option<RenderColorStageDiagnostics>,
    pub(crate) demand_identity: Option<FrameDemandIdentity>,
    pub(crate) execution_id: Option<FrameExecutionId>,
    /// Exact physical decode-attempt charge, released when this result is dropped.
    pub(crate) residency_work: Option<mondrian_playback::MediaWorkResourceLease>,
}

/// Broker dequeue decision that authorized or rejected worker execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaPreviewQueueDisposition {
    /// The broker granted an execution lease and codec work may begin.
    Ready,
    /// The broker rejected the queued binding before codec execution began.
    Expired,
}

/// Point at which cooperative cancellation became observable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaPreviewCancellationPhase {
    /// Deadline or obsolescence was resolved before codec work began.
    Queued,
    /// A worker lease began and cancellation was observed cooperatively.
    Executing,
}

/// Broker-clock timestamp of the first logical cancellation observation.
///
/// This is intentionally distinct from a concrete media checkpoint such as an
/// FFmpeg I/O interrupt, packet-read boundary, or decoder receive boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LogicalCancellationObserved {
    pub(crate) execution_elapsed_us: u64,
    pub(crate) request_elapsed_us: Option<u64>,
}

/// Shared stop signal for one bounded Preview media worker group.
#[derive(Default)]
pub(crate) struct PreviewShutdownSignal {
    requested: AtomicBool,
}

impl PreviewShutdownSignal {
    pub(crate) fn request(&self) -> bool {
        self.requested.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
}

pub(crate) fn media_preview_worker(
    lane: MediaPreviewWorkerLane,
    jobs: MediaPreviewJobQueueReceiver,
    results: mpsc::SyncSender<MediaPreviewResult>,
    work_notifier: PreviewWorkNotifier,
    scheduler: MediaPreviewScheduler,
    shutdown: Arc<PreviewShutdownSignal>,
    residency: Arc<PreviewDecodeResidencyCoordinator>,
    decode_context_bootstrap: PreviewDecodeSessionContextBootstrap,
) {
    media_preview_worker_with_decoder(
        lane,
        jobs,
        results,
        work_notifier,
        scheduler,
        shutdown,
        residency,
        decode_context_bootstrap,
        |job, queue_wait_us, decode_context, _recovery_revision, should_cancel| {
            decode_media_preview_with_context(job, queue_wait_us, decode_context, should_cancel)
        },
    );
}

fn media_preview_worker_with_decoder<DecodeJob>(
    lane: MediaPreviewWorkerLane,
    jobs: MediaPreviewJobQueueReceiver,
    results: mpsc::SyncSender<MediaPreviewResult>,
    work_notifier: PreviewWorkNotifier,
    scheduler: MediaPreviewScheduler,
    shutdown: Arc<PreviewShutdownSignal>,
    residency: Arc<PreviewDecodeResidencyCoordinator>,
    decode_context_bootstrap: PreviewDecodeSessionContextBootstrap,
    mut decode_job: DecodeJob,
) where
    DecodeJob: FnMut(
        MediaPreviewJob,
        u64,
        &mut PreviewDecodeSessionContext,
        u64,
        MediaPreviewCancelProbe,
    ) -> MediaPreviewResult,
{
    let _exit_notification = work_notifier.worker_exit_notification();
    let mut cancellation_observer =
        match MediaPreviewCancellationObserver::start(lane, scheduler.clone()) {
            Ok(observer) => observer,
            Err(error) => {
                tracing::error!(
                    ?lane,
                    "failed to start Preview media cancellation observer: {error}"
                );
                scheduler.close();
                return;
            }
        };
    // Codec and hardware-surface residency is explicitly worker-owned. The
    // worker can now release it at lifecycle boundaries without reaching
    // through an implicit media-layer thread-local cache.
    let mut decode_context = MediaPreviewWorkerDecodeContext::new(decode_context_bootstrap);
    let mut residency_revision = 0;
    // A family retirement whose native outputs are still leased (e.g. a
    // hardware-decoded still frame retained by the Frame Store or Viewer)
    // remains pending until the last native lease drops and this worker
    // destroys the codec. Native release wakes the existing Broker lifecycle
    // transport; acknowledging earlier would overlap old and new surface pools.
    let mut pending_native_retire = PendingMediaPreviewSessionRetirements::default();
    loop {
        if pending_native_retire.clear_released(&mut decode_context) {
            pending_native_retire.acknowledge_if_released(
                &mut decode_context,
                &residency,
                lane,
                residency_revision,
            );
            work_notifier.lifecycle_progressed();
        }
        if let Some(directive) = residency.worker_directive(lane, residency_revision) {
            pending_native_retire.release_device_roots = directive.retire_all_contexts();
            if directive.retire_context() {
                let families = if directive.retire_all_contexts() {
                    [
                        Some(PreviewDecodeSessionFamily::Playback),
                        Some(PreviewDecodeSessionFamily::Interactive),
                    ]
                } else {
                    if let Some(family) = directive.retired_family() {
                        pending_native_retire
                            .remove(opposite_preview_decode_session_family(family));
                    }
                    [directive.retired_family(), None]
                };
                for family in families.into_iter().flatten() {
                    if decode_context.family_native_outputs_released(family) {
                        decode_context.clear_family(family);
                        pending_native_retire.remove(family);
                    } else {
                        pending_native_retire.insert(family);
                    }
                }
                pending_native_retire.acknowledge_if_released(
                    &mut decode_context,
                    &residency,
                    lane,
                    directive.revision(),
                );
            }
            residency_revision = directive.revision();
        }

        let outcome = match jobs
            .recv_for_worker_outcome_timeout(lane, MEDIA_PREVIEW_DECODE_SESSION_IDLE_TIMEOUT)
        {
            MediaPreviewJobQueueWait::Work(outcome) => outcome,
            MediaPreviewJobQueueWait::Lifecycle => continue,
            // The active residency family is an explicit Runtime lifecycle
            // owner. An arbitrary quiet interval cannot retire a cold-source
            // Playback Session before its retained Timeline activation.
            MediaPreviewJobQueueWait::Idle => continue,
            MediaPreviewJobQueueWait::Closed => break,
        };
        let (job, dispatch_wait) = match outcome {
            MediaPreviewJobQueueReceive::Job { job, dispatch_wait } => (job, dispatch_wait),
            MediaPreviewJobQueueReceive::DroppedExpired { job, dispatch_wait } => {
                let Some(execution_id) = job.execution_id else {
                    if shutdown.is_requested() {
                        break;
                    }
                    continue;
                };
                let mut execution_guard =
                    MediaPreviewExecutionGuard::new(scheduler.clone(), execution_id);
                if shutdown.is_requested() {
                    scheduler.abandon_execution(execution_id);
                    execution_guard.disarm();
                    break;
                }
                let queue_wait_us = app_duration_us(job.enqueued_at.elapsed());
                let dispatch_wait_us = app_duration_us(dispatch_wait);
                let scheduler_evidence = scheduler.execution_cancellation_evidence(execution_id);
                let scheduler_cancellation =
                    scheduler_evidence.map(|evidence| evidence.cancellation);
                let reason = scheduler_cancellation
                    .map(|cancellation| {
                        media_preview_cancel_reason_from_execution(
                            cancellation,
                            job.priority,
                            job.access_mode,
                        )
                    })
                    .unwrap_or_else(|| {
                        media_preview_queued_expiration_reason(job.priority, job.access_mode)
                    });
                let logical_request_elapsed_us = scheduler_cancellation
                    .and_then(mondrian_playback::FrameExecutionCancellation::request_age)
                    .map(app_duration_us);
                let mut result = media_preview_canceled_result(
                    job,
                    queue_wait_us,
                    reason,
                    0,
                    Some(0),
                    logical_request_elapsed_us,
                );
                result.cancellation_phase = Some(MediaPreviewCancellationPhase::Queued);
                result.queue_disposition = MediaPreviewQueueDisposition::Expired;
                result.dispatch_wait_us = dispatch_wait_us;
                let publication = send_media_preview_result(
                    lane,
                    residency_revision,
                    &results,
                    &work_notifier,
                    &scheduler,
                    &shutdown,
                    &residency,
                    result,
                );
                execution_guard.disarm();
                match publication {
                    MediaPreviewResultPublication::Published => {}
                    MediaPreviewResultPublication::ResidencyTransition => continue,
                    MediaPreviewResultPublication::Stop => break,
                }
                continue;
            }
        };
        let Some(execution_id) = job.execution_id else {
            continue;
        };
        let mut execution_guard = MediaPreviewExecutionGuard::new(scheduler.clone(), execution_id);
        if shutdown.is_requested() {
            scheduler.abandon_execution(execution_id);
            execution_guard.disarm();
            break;
        }
        let queue_wait_us = app_duration_us(job.enqueued_at.elapsed());
        let dispatch_wait_us = app_duration_us(dispatch_wait);
        let scheduler_evidence = scheduler.execution_cancellation_evidence(execution_id);
        if let Some(evidence) = scheduler_evidence {
            let cancellation = evidence.cancellation;
            let reason = media_preview_cancel_reason_from_execution(
                cancellation,
                job.priority,
                job.access_mode,
            );
            let execution_age_us = app_duration_us(evidence.execution_age);
            let mut result = media_preview_canceled_result(
                job,
                queue_wait_us,
                reason,
                execution_age_us,
                Some(execution_age_us),
                cancellation.request_age().map(app_duration_us),
            );
            result.dispatch_wait_us = dispatch_wait_us;
            let publication = send_media_preview_result(
                lane,
                residency_revision,
                &results,
                &work_notifier,
                &scheduler,
                &shutdown,
                &residency,
                result,
            );
            execution_guard.disarm();
            match publication {
                MediaPreviewResultPublication::Published => {}
                MediaPreviewResultPublication::ResidencyTransition => continue,
                MediaPreviewResultPublication::Stop => break,
            }
            continue;
        }
        let decode_started_at = Instant::now();
        tracing::debug!(
            ?execution_id, ?lane,
            asset_id = %job.key.asset_id,
            source_sample = ?job.key.source_sample(),
            generation = job.generation,
            priority = ?job.priority,
            demand_identity = ?job.demand_identity,
            queue_wait_us, dispatch_wait_us,
            "Preview media execution began"
        );
        let panic_context =
            MediaPreviewWorkerPanicContext::from_job(&job, queue_wait_us, execution_id);
        let recovery_revision = decode_context.recovery_revision();
        let cancel_observation =
            match cancellation_observer.observe(execution_id, job.priority, job.access_mode) {
                Ok(observation) => observation,
                Err(()) => {
                    tracing::error!(
                        ?lane,
                        ?execution_id,
                        "Preview media cancellation observer disconnected before decode"
                    );
                    scheduler.fail_execution(execution_id);
                    execution_guard.disarm();
                    break;
                }
            };
        let result = catch_unwind(AssertUnwindSafe(|| {
            let worker_cancel_observation = cancel_observation.clone();
            decode_job(
                job,
                queue_wait_us,
                decode_context.context_mut(),
                recovery_revision,
                Box::new(move || worker_cancel_observation.is_canceled()),
            )
        }));
        let mut result = match result {
            Ok(result) => result,
            Err(payload) => {
                let panic_error = bounded_media_preview_worker_panic_error(payload.as_ref());
                let clear_panicked = decode_context.recover_after_panic();
                tracing::error!(
                    asset_id = %panic_context.key.asset_id,
                    execution_id = ?execution_id,
                    clear_panicked,
                    "{panic_error}"
                );
                panic_context.into_result(panic_error, app_duration_us(decode_started_at.elapsed()))
            }
        };
        result.dispatch_wait_us = dispatch_wait_us;
        tracing::debug!(
            ?execution_id,
            ?lane,
            decode_elapsed_us = result.decode_elapsed_us,
            worker_elapsed_us = app_duration_us(decode_started_at.elapsed()),
            "Preview media decoder returned"
        );
        scheduler.mark_execution_completed(execution_id);
        let observer_wait_started = tracing::enabled!(tracing::Level::DEBUG).then(Instant::now);
        let terminal = match cancellation_observer.finish(execution_id) {
            Ok(terminal) => terminal,
            Err(()) => {
                tracing::error!(
                    ?lane,
                    ?execution_id,
                    "Preview media cancellation observer disconnected after decode"
                );
                scheduler.fail_execution(execution_id);
                execution_guard.disarm();
                break;
            }
        };
        tracing::debug!(
            ?execution_id,
            ?lane,
            ?terminal,
            observer_wait_us = observer_wait_started.map(|start| app_duration_us(start.elapsed())),
            "Preview media cancellation observer acknowledged execution"
        );
        match terminal {
            MediaPreviewCancellationObserverTerminal::Canceled => {
                apply_media_preview_cancel_observation(&mut result, cancel_observation.snapshot());
            }
            MediaPreviewCancellationObserverTerminal::Completed => {}
            MediaPreviewCancellationObserverTerminal::Missing => {
                apply_media_preview_cancel_observation(
                    &mut result,
                    MediaPreviewCancelObservation {
                        reason: Some(MediaPreviewCancelReason::Obsolete),
                        logical_cancellation_observed: None,
                    },
                );
            }
            MediaPreviewCancellationObserverTerminal::Failed => {
                tracing::error!(
                    ?lane,
                    ?execution_id,
                    "Preview media cancellation observer failed to reach a terminal state"
                );
                scheduler.fail_execution(execution_id);
                execution_guard.disarm();
                break;
            }
        }
        if result.canceled && result.cancel_reason.is_none() {
            result.cancel_reason = Some(MediaPreviewCancelReason::Unknown);
        }
        if result.canceled
            && let Some(evidence) = scheduler.execution_cancellation_evidence(execution_id)
        {
            result.decode_elapsed_us = app_duration_us(evidence.execution_age);
        }
        let publication = send_media_preview_result(
            lane,
            residency_revision,
            &results,
            &work_notifier,
            &scheduler,
            &shutdown,
            &residency,
            result,
        );
        execution_guard.disarm();
        match publication {
            MediaPreviewResultPublication::Published => {}
            MediaPreviewResultPublication::ResidencyTransition => continue,
            MediaPreviewResultPublication::Stop => break,
        }
    }
    cancellation_observer.shutdown_and_join();
    decode_context.clear();
}

struct MediaPreviewExecutionGuard {
    scheduler: MediaPreviewScheduler,
    execution_id: FrameExecutionId,
    armed: bool,
}

impl MediaPreviewExecutionGuard {
    fn new(scheduler: MediaPreviewScheduler, execution_id: FrameExecutionId) -> Self {
        Self { scheduler, execution_id, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for MediaPreviewExecutionGuard {
    fn drop(&mut self) {
        if self.armed {
            // This is the last-resort exact-binding cleanup for panics outside
            // the per-job catch boundary (context recovery, tracing, result
            // publication, or future worker-local glue). The job/result stack
            // independently drops its move-only physical residency attempt.
            self.scheduler.fail_execution(self.execution_id);
        }
    }
}

struct MediaPreviewWorkerDecodeContext {
    bootstrap: PreviewDecodeSessionContextBootstrap,
    context: PreviewDecodeSessionContext,
    recovery_revision: u64,
}

impl MediaPreviewWorkerDecodeContext {
    fn new(bootstrap: PreviewDecodeSessionContextBootstrap) -> Self {
        let context = bootstrap.clone_for_sequential_recovery().build();
        Self { bootstrap, context, recovery_revision: 0 }
    }

    fn context_mut(&mut self) -> &mut PreviewDecodeSessionContext {
        &mut self.context
    }

    fn recovery_revision(&self) -> u64 {
        self.recovery_revision
    }

    fn family_native_outputs_released(&self, family: PreviewDecodeSessionFamily) -> bool {
        self.context.family_native_outputs_released(family)
    }

    fn clear_family(&mut self, family: PreviewDecodeSessionFamily) {
        self.context.clear_family(family);
    }

    fn clear(&mut self) {
        self.context.clear();
    }

    /// Retire every potentially poisoned codec/demux resource before the next job.
    ///
    /// The replacement is built from the same worker bootstrap only after the
    /// old context has stopped executing. A panic in best-effort cleanup is
    /// contained as well; replacement construction does not reuse Session state.
    fn recover_after_panic(&mut self) -> bool {
        let clear_panicked = catch_unwind(AssertUnwindSafe(|| self.context.clear())).is_err();
        self.context = self.bootstrap.clone_for_sequential_recovery().build();
        self.recovery_revision = self.recovery_revision.saturating_add(1);
        clear_panicked
    }
}

const fn opposite_preview_decode_session_family(
    family: PreviewDecodeSessionFamily,
) -> PreviewDecodeSessionFamily {
    match family {
        PreviewDecodeSessionFamily::Playback => PreviewDecodeSessionFamily::Interactive,
        PreviewDecodeSessionFamily::Interactive => PreviewDecodeSessionFamily::Playback,
    }
}

#[derive(Default)]
struct PendingMediaPreviewSessionRetirements {
    playback: bool,
    interactive: bool,
    release_device_roots: bool,
}

impl PendingMediaPreviewSessionRetirements {
    fn acknowledge_if_released(
        &mut self,
        context: &mut MediaPreviewWorkerDecodeContext,
        residency: &PreviewDecodeResidencyCoordinator,
        lane: MediaPreviewWorkerLane,
        revision: u64,
    ) {
        if !self.playback && !self.interactive {
            if self.release_device_roots {
                // The all-context directive consumes idle device roots only
                // after both families' native leases and codec owners retire.
                context.clear();
                self.release_device_roots = false;
            }
            residency.acknowledge_retirement(lane, revision);
        }
    }

    fn insert(&mut self, family: PreviewDecodeSessionFamily) {
        match family {
            PreviewDecodeSessionFamily::Playback => self.playback = true,
            PreviewDecodeSessionFamily::Interactive => self.interactive = true,
        }
    }

    fn remove(&mut self, family: PreviewDecodeSessionFamily) {
        match family {
            PreviewDecodeSessionFamily::Playback => self.playback = false,
            PreviewDecodeSessionFamily::Interactive => self.interactive = false,
        }
    }

    fn clear_released(&mut self, context: &mut MediaPreviewWorkerDecodeContext) -> bool {
        let mut progressed = false;
        if self.playback
            && context.family_native_outputs_released(PreviewDecodeSessionFamily::Playback)
        {
            context.clear_family(PreviewDecodeSessionFamily::Playback);
            self.playback = false;
            progressed = true;
        }
        if self.interactive
            && context.family_native_outputs_released(PreviewDecodeSessionFamily::Interactive)
        {
            context.clear_family(PreviewDecodeSessionFamily::Interactive);
            self.interactive = false;
            progressed = true;
        }
        progressed
    }
}

struct MediaPreviewWorkerPanicContext {
    key: MediaPreviewKey,
    generation: u64,
    priority: MediaPreviewRequestPriority,
    access_mode: PreviewDecodeAccessMode,
    queue_wait_us: u64,
    deadline_at: Option<Instant>,
    demand_identity: Option<FrameDemandIdentity>,
    execution_id: FrameExecutionId,
}

impl MediaPreviewWorkerPanicContext {
    fn from_job(job: &MediaPreviewJob, queue_wait_us: u64, execution_id: FrameExecutionId) -> Self {
        Self {
            key: job.key.clone(),
            generation: job.generation,
            priority: job.priority,
            access_mode: job.access_mode,
            queue_wait_us,
            deadline_at: job.deadline_at,
            demand_identity: job.demand_identity,
            execution_id,
        }
    }

    fn into_result(self, error: String, decode_elapsed_us: u64) -> MediaPreviewResult {
        MediaPreviewResult {
            key: self.key,
            frame: None,
            error: Some(error),
            failure_reason: Some(MediaPreviewFailureReason::WorkerPanicked),
            generation: self.generation,
            priority: self.priority,
            access_mode: self.access_mode,
            queue_disposition: MediaPreviewQueueDisposition::Ready,
            queue_wait_us: self.queue_wait_us,
            dispatch_wait_us: 0,
            decode_elapsed_us,
            deadline_at: self.deadline_at,
            logical_cancellation_observed: None,
            canceled: false,
            cancellation_phase: None,
            cancel_reason: None,
            concrete_media_checkpoint: None,
            decode_diagnostics: None,
            color_diagnostics: None,
            color_stage_diagnostics: None,
            demand_identity: self.demand_identity,
            execution_id: Some(self.execution_id),
            // The panicked stack already dropped the move-only attempt lease.
            // A failure result must never retain or fabricate physical residency.
            residency_work: None,
        }
    }
}

fn bounded_media_preview_worker_panic_error(payload: &(dyn Any + Send)) -> String {
    const PREFIX: &str = "preview media worker panicked: ";
    let detail = payload
        .downcast_ref::<&'static str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("panic payload is not a string");
    let detail_budget = MEDIA_PREVIEW_WORKER_PANIC_ERROR_MAX_BYTES.saturating_sub(PREFIX.len());
    let detail = bounded_media_preview_worker_panic_detail(detail, detail_budget);
    let mut error = String::with_capacity(PREFIX.len().saturating_add(detail.len()));
    error.push_str(PREFIX);
    error.push_str(&detail);
    error
}

fn bounded_media_preview_worker_panic_detail(detail: &str, max_bytes: usize) -> String {
    if detail.len() <= max_bytes {
        return detail.to_owned();
    }
    if max_bytes <= MEDIA_PREVIEW_WORKER_PANIC_TRUNCATION_SUFFIX.len() {
        return MEDIA_PREVIEW_WORKER_PANIC_TRUNCATION_SUFFIX[..max_bytes].to_owned();
    }
    let content_budget =
        max_bytes.saturating_sub(MEDIA_PREVIEW_WORKER_PANIC_TRUNCATION_SUFFIX.len());
    let mut content_end = content_budget.min(detail.len());
    while content_end > 0 && !detail.is_char_boundary(content_end) {
        content_end -= 1;
    }
    let mut bounded = String::with_capacity(max_bytes);
    bounded.push_str(&detail[..content_end]);
    bounded.push_str(MEDIA_PREVIEW_WORKER_PANIC_TRUNCATION_SUFFIX);
    bounded
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaPreviewResultPublication {
    Published,
    ResidencyTransition,
    Stop,
}

fn send_media_preview_result(
    lane: MediaPreviewWorkerLane,
    residency_revision: u64,
    results: &mpsc::SyncSender<MediaPreviewResult>,
    work_notifier: &PreviewWorkNotifier,
    scheduler: &MediaPreviewScheduler,
    shutdown: &PreviewShutdownSignal,
    residency: &PreviewDecodeResidencyCoordinator,
    mut result: MediaPreviewResult,
) -> MediaPreviewResultPublication {
    let execution_id = result.execution_id;
    let publication_started = tracing::enabled!(tracing::Level::DEBUG).then(Instant::now);
    if let Some(execution_id) = execution_id {
        scheduler.mark_execution_completed(execution_id);
    }

    loop {
        if shutdown.is_requested() {
            abandon_media_preview_result(scheduler, execution_id);
            return MediaPreviewResultPublication::Stop;
        }
        if residency
            .worker_directive(lane, residency_revision)
            .is_some_and(|directive| directive.retire_context())
        {
            // A completed native result may own a decoder surface even before
            // it reaches the foreground pump. Do not let completion-channel
            // backpressure delay destruction of an obsolete surface pool.
            resolve_retired_media_preview_result(scheduler, execution_id);
            return MediaPreviewResultPublication::ResidencyTransition;
        }
        match results.try_send(result) {
            Ok(()) => {
                work_notifier.result_became_pollable();
                tracing::debug!(
                    ?execution_id,
                    ?lane,
                    publication_us =
                        publication_started.map(|start| app_duration_us(start.elapsed())),
                    "Preview media result transport accepted execution"
                );
                return MediaPreviewResultPublication::Published;
            }
            Err(mpsc::TrySendError::Full(returned)) => {
                result = returned;
                std::thread::sleep(MEDIA_PREVIEW_LIFECYCLE_POLL_INTERVAL);
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                abandon_media_preview_result(scheduler, execution_id);
                return MediaPreviewResultPublication::Stop;
            }
        }
    }
}

fn abandon_media_preview_result(
    scheduler: &MediaPreviewScheduler,
    execution_id: Option<FrameExecutionId>,
) {
    if let Some(execution_id) = execution_id {
        scheduler.abandon_execution(execution_id);
    }
}

fn resolve_retired_media_preview_result(
    scheduler: &MediaPreviewScheduler,
    execution_id: Option<FrameExecutionId>,
) {
    if let Some(execution_id) = execution_id {
        // The transport-family transition invalidates publication authority,
        // but the Runtime remains alive. Resolve the completed binding as
        // non-reusable so it cannot survive as hidden pending work.
        let _ = scheduler.resolve_execution(execution_id, false);
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct MediaPreviewCancelObservation {
    reason: Option<MediaPreviewCancelReason>,
    logical_cancellation_observed: Option<LogicalCancellationObserved>,
}

fn lock_media_preview_cancel_observation(
    observation: &Mutex<MediaPreviewCancelObservation>,
) -> std::sync::MutexGuard<'_, MediaPreviewCancelObservation> {
    observation.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn apply_media_preview_cancel_observation(
    result: &mut MediaPreviewResult,
    observation: MediaPreviewCancelObservation,
) {
    let Some(reason) = observation.reason else {
        return;
    };
    result.frame = None;
    result.error = None;
    result.failure_reason = None;
    result.canceled = true;
    result.cancellation_phase = Some(MediaPreviewCancellationPhase::Executing);
    result.cancel_reason = Some(reason);
    result.logical_cancellation_observed = observation.logical_cancellation_observed;
}

pub(crate) fn media_preview_canceled_result(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    reason: MediaPreviewCancelReason,
    decode_elapsed_us: u64,
    logical_execution_elapsed_us: Option<u64>,
    logical_request_elapsed_us: Option<u64>,
) -> MediaPreviewResult {
    let demand_identity = job.demand_identity;
    let execution_id = job.execution_id;
    MediaPreviewResult {
        key: job.key,
        frame: None,
        error: None,
        failure_reason: None,
        generation: job.generation,
        priority: job.priority,
        access_mode: job.access_mode,
        queue_disposition: MediaPreviewQueueDisposition::Ready,
        queue_wait_us,
        dispatch_wait_us: 0,
        decode_elapsed_us,
        deadline_at: job.deadline_at,
        logical_cancellation_observed: logical_execution_elapsed_us.map(|execution_elapsed_us| {
            LogicalCancellationObserved {
                execution_elapsed_us,
                request_elapsed_us: logical_request_elapsed_us,
            }
        }),
        canceled: true,
        cancellation_phase: Some(MediaPreviewCancellationPhase::Executing),
        cancel_reason: Some(reason),
        concrete_media_checkpoint: None,
        decode_diagnostics: None,
        color_diagnostics: None,
        color_stage_diagnostics: None,
        demand_identity,
        execution_id,
        residency_work: job.residency_work,
    }
}

#[cfg(test)]
pub(crate) fn decode_media_preview(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    should_cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> MediaPreviewResult {
    decode_media_preview_inner(job, queue_wait_us, None, should_cancel)
}

pub(crate) fn decode_media_preview_with_context(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    decode_context: &mut PreviewDecodeSessionContext,
    should_cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> MediaPreviewResult {
    decode_media_preview_inner(job, queue_wait_us, Some(decode_context), should_cancel)
}

fn media_preview_cpu_result(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    decode_elapsed_us: u64,
    outcome: PreviewDecodeOutcome,
) -> MediaPreviewResult {
    let (decoded, diagnostics, execution, evidence, sampled_resolution) = match outcome {
        PreviewDecodeOutcome::Frame(frame) => {
            let diagnostics = frame.diagnostics;
            let execution = frame.decode_execution;
            let evidence = MediaPreviewDecodedFrameEvidence::CpuRgba8 {
                width: frame.width,
                height: frame.height,
                color_contract: frame.color_contract,
                selected_pts: diagnostics.selected_pts,
                surface_format: diagnostics.decoded_surface_format,
                sampling: diagnostics.decoded_video_sampling,
                execution,
            };
            let sampled_resolution =
                mondrian_core::Resolution { width: frame.width, height: frame.height };
            (
                mondrian_renderer::DecodedCpuSourceFrame::from(frame),
                diagnostics,
                execution,
                evidence,
                sampled_resolution,
            )
        }
        PreviewDecodeOutcome::FloatFrame(frame) => {
            let diagnostics = frame.diagnostics;
            let execution = frame.decode_execution;
            let evidence = MediaPreviewDecodedFrameEvidence::CpuRgbaF32 {
                width: frame.width,
                height: frame.height,
                color_contract: frame.color_contract,
                selected_pts: diagnostics.selected_pts,
                surface_format: diagnostics.decoded_surface_format,
                sampling: diagnostics.decoded_video_sampling,
                execution,
            };
            let sampled_resolution =
                mondrian_core::Resolution { width: frame.width, height: frame.height };
            (
                mondrian_renderer::DecodedCpuSourceFrame::from(frame),
                diagnostics,
                execution,
                evidence,
                sampled_resolution,
            )
        }
        PreviewDecodeOutcome::Unorm16Frame(frame) => {
            let diagnostics = frame.diagnostics;
            let execution = frame.decode_execution;
            let evidence = MediaPreviewDecodedFrameEvidence::CpuRgbaUnorm16 {
                width: frame.width,
                height: frame.height,
                color_contract: frame.color_contract,
                selected_pts: diagnostics.selected_pts,
                surface_format: diagnostics.decoded_surface_format,
                sampling: diagnostics.decoded_video_sampling,
                execution,
            };
            let sampled_resolution =
                mondrian_core::Resolution { width: frame.width, height: frame.height };
            (
                mondrian_renderer::DecodedCpuSourceFrame::from(frame),
                diagnostics,
                execution,
                evidence,
                sampled_resolution,
            )
        }
        PreviewDecodeOutcome::CpuYuvFrame(_)
        | PreviewDecodeOutcome::NativeGpuFrame(_)
        | PreviewDecodeOutcome::Canceled(_) => {
            unreachable!("CPU source helper only receives RGBA outcomes")
        }
    };
    let presentation_quality = match preview_decode_presentation_quality(&diagnostics) {
        Ok(quality) => quality,
        Err(reason) => {
            return media_preview_temporal_failure(
                job,
                queue_wait_us,
                decode_elapsed_us,
                diagnostics,
                reason,
            );
        }
    };
    let sampling = match job.key.picture_geometry.image_sampling(sampled_resolution) {
        Ok(sampling) => sampling,
        Err(error) => {
            return media_preview_alpha_failure(
                job,
                queue_wait_us,
                decode_elapsed_us,
                diagnostics,
                error.to_string(),
            )
        }
    };
    let frame_identity = media_preview_frame_identity(&job.key, evidence);
    let prepared_source = match prepare_decoded_cpu_source_frame(
        decoded,
        job.key.alpha_interpretation,
        job.key.preparation_intent.clone(),
        sampling,
    ) {
        Ok(source) => source,
        Err(error) => {
            return media_preview_alpha_failure(
                job,
                queue_wait_us,
                decode_elapsed_us,
                diagnostics,
                error.to_string(),
            );
        }
    };
    let gpu_source =
        MediaPreviewGpuSourceFrame::from_decode_diagnostics(prepared_source, diagnostics);
    let render_cache_source_fingerprint =
        super::preview_render_cache_identity::canonical_media_source_fingerprint(&job.key).ok();
    let frame = MediaPreviewFrame::from_source(
        gpu_source,
        job.key.source_resolution,
        frame_identity,
        presentation_quality,
        PreviewDecodeExecutionSummary::from_path(execution),
    )
    .with_decoded_picture(evidence, &diagnostics)
    .with_render_cache_source_fingerprint(render_cache_source_fingerprint)
    .with_picture_geometry(job.key.picture_geometry)
    .with_cross_call_reuse(diagnostics.selected_pts.is_some());
    MediaPreviewResult {
        key: job.key,
        frame: Some(frame),
        error: None,
        failure_reason: None,
        generation: job.generation,
        priority: job.priority,
        access_mode: job.access_mode,
        queue_disposition: MediaPreviewQueueDisposition::Ready,
        queue_wait_us,
        dispatch_wait_us: 0,
        decode_elapsed_us,
        deadline_at: job.deadline_at,
        logical_cancellation_observed: None,
        canceled: false,
        cancellation_phase: None,
        cancel_reason: None,
        concrete_media_checkpoint: None,
        decode_diagnostics: Some(diagnostics),
        color_diagnostics: None,
        color_stage_diagnostics: None,
        demand_identity: job.demand_identity,
        execution_id: job.execution_id,
        residency_work: job.residency_work,
    }
}

fn decode_media_preview_inner(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    decode_context: Option<&mut PreviewDecodeSessionContext>,
    should_cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> MediaPreviewResult {
    let decode_started_at = Instant::now();
    let logical_resolution = job.key.source_resolution;
    let picture_geometry = job.key.picture_geometry;
    let priority = job.priority;
    let access_mode = job.access_mode;
    let deadline_at = job.deadline_at;
    let demand_identity = job.demand_identity;
    let execution_id = job.execution_id;
    let render_cache_source_fingerprint =
        super::preview_render_cache_identity::canonical_media_source_fingerprint(&job.key).ok();
    let hardware_decode_request =
        if job.key.source_has_alpha() && !job.key.decode.source().permits_native_output() {
            PreviewHardwareDecodeRequest::Auto
        } else {
            job.hardware_decode_request
        };
    let decode_outcome = decode_media_preview_for_access_mode(
        &job.key.decode,
        access_mode,
        job.adaptive_hints,
        hardware_decode_request,
        job.hardware_decode_device_selector,
        decode_context,
        should_cancel,
    );
    let decode_elapsed_us = app_duration_us(decode_started_at.elapsed());
    match decode_outcome {
        Ok(
            cpu @ (PreviewDecodeOutcome::Frame(_)
            | PreviewDecodeOutcome::FloatFrame(_)
            | PreviewDecodeOutcome::Unorm16Frame(_)),
        ) => media_preview_cpu_result(job, queue_wait_us, decode_elapsed_us, cpu),
        Ok(PreviewDecodeOutcome::CpuYuvFrame(frame)) => {
            let decode_diagnostics = frame.diagnostics;
            if job.key.source_has_alpha() && frame.alpha_plane().is_none() {
                return media_preview_alpha_failure(
                    job,
                    queue_wait_us,
                    decode_elapsed_us,
                    decode_diagnostics,
                    "alpha-bearing media reached an opaque compact YUV preview payload".to_owned(),
                );
            }
            let decode_execution = frame.decode_execution;
            let presentation_quality =
                match preview_decode_presentation_quality(&decode_diagnostics) {
                    Ok(quality) => quality,
                    Err(reason) => {
                        return media_preview_temporal_failure(
                            job,
                            queue_wait_us,
                            decode_elapsed_us,
                            decode_diagnostics,
                            reason,
                        );
                    }
                };
            let evidence = MediaPreviewDecodedFrameEvidence::CpuYuv {
                width: frame.width,
                height: frame.height,
                selected_pts: decode_diagnostics.selected_pts,
                surface_format: decode_diagnostics.decoded_surface_format,
                sampling: frame.video_sampling,
                execution: decode_execution,
            };
            let frame_identity = media_preview_frame_identity(&job.key, evidence);
            let sampled_resolution = job
                .key
                .decode
                .representation()
                .materialization_extent_for_source(logical_resolution);
            let Some(input_transform) = job.key.preparation_intent.color_transform().cloned()
            else {
                return media_preview_alpha_failure(
                    job,
                    queue_wait_us,
                    decode_elapsed_us,
                    decode_diagnostics,
                    "data-texture decode unexpectedly produced compact CPU YUV".to_owned(),
                );
            };
            let cpu_yuv_source = MediaPreviewCpuYuvSourceFrame::from_decode(frame, input_transform);
            MediaPreviewResult {
                key: job.key,
                frame: Some(
                    MediaPreviewFrame::from_cpu_yuv(
                        cpu_yuv_source,
                        sampled_resolution,
                        logical_resolution,
                        frame_identity,
                        presentation_quality,
                        PreviewDecodeExecutionSummary::from_path(decode_execution),
                    )
                    .with_decoded_picture(evidence, &decode_diagnostics)
                    .with_render_cache_source_fingerprint(render_cache_source_fingerprint)
                    .with_picture_geometry(picture_geometry)
                    .with_cross_call_reuse(decode_diagnostics.selected_pts.is_some()),
                ),
                error: None,
                failure_reason: None,
                generation: job.generation,
                priority,
                access_mode,
                queue_disposition: MediaPreviewQueueDisposition::Ready,
                queue_wait_us,
                dispatch_wait_us: 0,
                decode_elapsed_us,
                deadline_at,
                logical_cancellation_observed: None,
                canceled: false,
                cancellation_phase: None,
                cancel_reason: None,
                concrete_media_checkpoint: None,
                decode_diagnostics: Some(decode_diagnostics),
                color_diagnostics: None,
                color_stage_diagnostics: None,
                demand_identity,
                execution_id,
                residency_work: job.residency_work,
            }
        }
        Ok(PreviewDecodeOutcome::NativeGpuFrame(frame)) => {
            let decode_diagnostics = frame.diagnostics;
            if job.key.source_has_alpha()
                && !frame.surface_format.descriptor().is_some_and(|surface| surface.has_alpha)
            {
                return media_preview_alpha_failure(
                    job,
                    queue_wait_us,
                    decode_elapsed_us,
                    decode_diagnostics,
                    "alpha-bearing media reached an opaque native GPU preview surface".to_owned(),
                );
            }
            let decode_execution = decode_diagnostics.execution_path();
            let presentation_quality =
                match preview_decode_presentation_quality(&decode_diagnostics) {
                    Ok(quality) => quality,
                    Err(reason) => {
                        return media_preview_temporal_failure(
                            job,
                            queue_wait_us,
                            decode_elapsed_us,
                            decode_diagnostics,
                            reason,
                        );
                    }
                };
            let evidence = MediaPreviewDecodedFrameEvidence::NativeGpu {
                width: frame.width,
                height: frame.height,
                selected_pts: decode_diagnostics.selected_pts,
                surface_format: frame.surface_format,
                sampling: decode_diagnostics.decoded_video_sampling,
                handle_kind: frame.handle_kind(),
                execution: decode_execution,
            };
            let frame_identity = media_preview_frame_identity(&job.key, evidence);
            let Some(input_transform) = job.key.preparation_intent.color_transform().cloned()
            else {
                return media_preview_alpha_failure(
                    job,
                    queue_wait_us,
                    decode_elapsed_us,
                    decode_diagnostics,
                    "data-texture decode unexpectedly produced a native GPU surface".to_owned(),
                );
            };
            let Some(source_color_space) = job.key.decode.source_color().color_space() else {
                return media_preview_alpha_failure(
                    job,
                    queue_wait_us,
                    decode_elapsed_us,
                    decode_diagnostics,
                    "native GPU decode contract is missing a color-managed source identity"
                        .to_owned(),
                );
            };
            // The sampled extent is the native surface's own representation
            // extent, never an output/composition extent. Scaling to the
            // composition target is owned by the compositor/spatial stage.
            let sampled_resolution =
                mondrian_core::Resolution { width: frame.width, height: frame.height };
            let native_source = MediaPreviewNativeSourceFrame::from_native_frame(
                frame,
                source_color_space,
                input_transform,
            );
            MediaPreviewResult {
                key: job.key,
                frame: Some(
                    MediaPreviewFrame::from_native(
                        native_source,
                        sampled_resolution,
                        logical_resolution,
                        frame_identity,
                        presentation_quality,
                        PreviewDecodeExecutionSummary::from_path(decode_execution),
                    )
                    .with_decoded_picture(evidence, &decode_diagnostics)
                    .with_render_cache_source_fingerprint(render_cache_source_fingerprint)
                    .with_picture_geometry(picture_geometry)
                    .with_cross_call_reuse(decode_diagnostics.selected_pts.is_some()),
                ),
                error: None,
                failure_reason: None,
                generation: job.generation,
                priority,
                access_mode,
                queue_disposition: MediaPreviewQueueDisposition::Ready,
                queue_wait_us,
                dispatch_wait_us: 0,
                decode_elapsed_us,
                deadline_at,
                logical_cancellation_observed: None,
                canceled: false,
                cancellation_phase: None,
                cancel_reason: None,
                concrete_media_checkpoint: None,
                decode_diagnostics: Some(decode_diagnostics),
                color_diagnostics: None,
                color_stage_diagnostics: None,
                demand_identity,
                execution_id,
                residency_work: job.residency_work,
            }
        }
        Ok(PreviewDecodeOutcome::Canceled(cancellation)) => MediaPreviewResult {
            key: job.key,
            frame: None,
            error: None,
            failure_reason: None,
            generation: job.generation,
            priority,
            access_mode,
            queue_disposition: MediaPreviewQueueDisposition::Ready,
            queue_wait_us,
            dispatch_wait_us: 0,
            decode_elapsed_us,
            deadline_at,
            logical_cancellation_observed: None,
            canceled: true,
            cancellation_phase: Some(MediaPreviewCancellationPhase::Executing),
            cancel_reason: None,
            concrete_media_checkpoint: Some(cancellation),
            decode_diagnostics: None,
            color_diagnostics: None,
            color_stage_diagnostics: None,
            demand_identity,
            execution_id,
            residency_work: job.residency_work,
        },
        Err(err) => {
            let failure_reason = media_preview_failure_reason(&err);
            MediaPreviewResult {
                key: job.key,
                frame: None,
                error: Some(err.to_string()),
                failure_reason: Some(failure_reason),
                generation: job.generation,
                priority,
                access_mode,
                queue_disposition: MediaPreviewQueueDisposition::Ready,
                queue_wait_us,
                dispatch_wait_us: 0,
                decode_elapsed_us,
                deadline_at,
                logical_cancellation_observed: None,
                canceled: false,
                cancellation_phase: None,
                cancel_reason: None,
                concrete_media_checkpoint: None,
                decode_diagnostics: None,
                color_diagnostics: None,
                color_stage_diagnostics: None,
                demand_identity,
                execution_id,
                residency_work: job.residency_work,
            }
        }
    }
}

fn media_preview_alpha_failure(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    decode_elapsed_us: u64,
    decode_diagnostics: PreviewDecodeDiagnostics,
    error: String,
) -> MediaPreviewResult {
    MediaPreviewResult {
        key: job.key,
        frame: None,
        error: Some(error),
        failure_reason: Some(MediaPreviewFailureReason::DecodeError),
        generation: job.generation,
        priority: job.priority,
        access_mode: job.access_mode,
        queue_disposition: MediaPreviewQueueDisposition::Ready,
        queue_wait_us,
        dispatch_wait_us: 0,
        decode_elapsed_us,
        deadline_at: job.deadline_at,
        logical_cancellation_observed: None,
        canceled: false,
        cancellation_phase: None,
        cancel_reason: None,
        concrete_media_checkpoint: None,
        decode_diagnostics: Some(decode_diagnostics),
        color_diagnostics: None,
        color_stage_diagnostics: None,
        demand_identity: job.demand_identity,
        execution_id: job.execution_id,
        residency_work: job.residency_work,
    }
}

fn media_preview_temporal_failure(
    job: MediaPreviewJob,
    queue_wait_us: u64,
    decode_elapsed_us: u64,
    decode_diagnostics: PreviewDecodeDiagnostics,
    reason: MediaPreviewFailureReason,
) -> MediaPreviewResult {
    MediaPreviewResult {
        key: job.key,
        frame: None,
        error: Some(format!(
            "exact {:?} preview request selected a different source timestamp: requested={:?}, selected={:?}",
            decode_diagnostics.access_mode,
            decode_diagnostics.requested_pts,
            decode_diagnostics.selected_pts,
        )),
        failure_reason: Some(reason),
        generation: job.generation,
        priority: job.priority,
        access_mode: job.access_mode,
        queue_disposition: MediaPreviewQueueDisposition::Ready,
        queue_wait_us,
        dispatch_wait_us: 0,
        decode_elapsed_us,
        deadline_at: job.deadline_at,
        logical_cancellation_observed: None,
        canceled: false,
        cancellation_phase: None,
        cancel_reason: None,
        concrete_media_checkpoint: None,
        decode_diagnostics: Some(decode_diagnostics),
        color_diagnostics: None,
        color_stage_diagnostics: None,
        demand_identity: job.demand_identity,
        execution_id: job.execution_id,
        residency_work: job.residency_work,
    }
}

fn media_preview_failure_reason(err: &MondrianError) -> MediaPreviewFailureReason {
    match err {
        MondrianError::DecodeTimeout { .. } => MediaPreviewFailureReason::Timeout,
        MondrianError::MediaExecutionResourceUnavailable { operation, .. } => {
            MediaPreviewFailureReason::ExecutionResourceUnavailable { operation }
        }
        MondrianError::DecodeBudgetExhausted { .. } => {
            MediaPreviewFailureReason::ForwardDecodeBudgetExhausted
        }
        MondrianError::DecodeTemporalMismatch { .. } => MediaPreviewFailureReason::TemporalMismatch,
        _ => MediaPreviewFailureReason::DecodeError,
    }
}

fn decode_media_preview_for_access_mode(
    key: &PreviewDecodeKey,
    access_mode: PreviewDecodeAccessMode,
    adaptive_hints: PreviewDecodeAdaptiveHints,
    hardware_decode_request: PreviewHardwareDecodeRequest,
    hardware_decode_device_selector: Option<HwAccelDeviceSelector>,
    decode_context: Option<&mut PreviewDecodeSessionContext>,
    should_cancel: impl Fn() -> bool + Send + Sync + 'static,
) -> mondrian_core::Result<PreviewDecodeOutcome> {
    let request = PreviewDecodeRequest::from_key(key, access_mode)
        .with_adaptive_hints(adaptive_hints)
        .with_hardware_decode_request(hardware_decode_request)
        .with_hardware_decode_device_selector(hardware_decode_device_selector);
    match decode_context {
        Some(context) => context.decode_cancellable(request, should_cancel),
        None => decode_preview_frame_cancellable(request, should_cancel),
    }
}

fn app_duration_us(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MediaPreviewDecodedFrameEvidence {
    CpuRgba8 {
        width: u32,
        height: u32,
        color_contract: DecodedRgbaFrameContract,
        selected_pts: Option<i64>,
        surface_format: DecodedVideoSurfaceFormat,
        sampling: DecodedVideoSampling,
        execution: PreviewDecodeExecutionPath,
    },
    CpuRgbaF32 {
        width: u32,
        height: u32,
        color_contract: DecodedRgbaFrameContract,
        selected_pts: Option<i64>,
        surface_format: DecodedVideoSurfaceFormat,
        sampling: DecodedVideoSampling,
        execution: PreviewDecodeExecutionPath,
    },
    CpuRgbaUnorm16 {
        width: u32,
        height: u32,
        color_contract: DecodedRgbaFrameContract,
        selected_pts: Option<i64>,
        surface_format: DecodedVideoSurfaceFormat,
        sampling: DecodedVideoSampling,
        execution: PreviewDecodeExecutionPath,
    },
    CpuYuv {
        width: u32,
        height: u32,
        selected_pts: Option<i64>,
        surface_format: DecodedVideoSurfaceFormat,
        sampling: DecodedVideoSampling,
        execution: PreviewDecodeExecutionPath,
    },
    NativeGpu {
        width: u32,
        height: u32,
        selected_pts: Option<i64>,
        surface_format: DecodedVideoSurfaceFormat,
        sampling: DecodedVideoSampling,
        handle_kind: DecodedGpuFrameHandleKind,
        execution: PreviewDecodeExecutionPath,
    },
}

pub(crate) fn media_preview_frame_identity(
    key: &MediaPreviewKey,
    evidence: MediaPreviewDecodedFrameEvidence,
) -> PreviewSemanticIdentity {
    let mut builder =
        PreviewSemanticIdentityBuilder::new(b"mondrian.preview.decoded-media-frame.v2");
    key.hash(&mut builder);
    evidence.hash(&mut builder);
    builder.finish_identity()
}

#[cfg(test)]
#[path = "preview_media_task/tests.rs"]
mod tests;
