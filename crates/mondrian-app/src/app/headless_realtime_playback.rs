//! Shared validation/test coordinator for production Headless realtime playback.
//!
//! This module is the sole interpreter for Headless current-candidate,
//! queue-publication, callback-retirement, successor, and bounded-wait
//! ordering. Qualification and performance producers may observe executions;
//! they must not implement a second coordinator.

// The remaining COL-047 concrete runtime will consume the interval methods in
// non-test validation builds; keep that future wiring compilable without
// widening this low-level module's visibility in the interim.
#![cfg_attr(not(test), allow(dead_code))]

use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Serialize;

#[cfg(all(test, feature = "validation"))]
use super::audio_playback_acceptance::ProfessionalVideoCoordinatorObservation;
use super::endurance_shutdown::{AppBackgroundDomainSnapshot, AppBackgroundEnduranceSnapshot};
use super::headless_preview_presentation::{
    drive_headless_gpu_submission, prepare_headless_preview_successor,
    present_headless_preview_candidate, present_headless_preview_candidate_at,
    retain_headless_preview_lookahead, stage_headless_preview_lookahead,
    HeadlessCompletedGpuDisposition, HeadlessPresentedOutput, HeadlessPreviewCandidate,
    HeadlessPreviewRuntime,
};
use super::headless_viewer_gpu::{
    HeadlessGpuCompletionDeadline, HeadlessPreviewGpuDependencyBarrierEvidence,
    HeadlessViewerGpuAdapter, HeadlessViewerGpuEnduranceSnapshot, HeadlessViewerGpuExecution,
};
use super::native_video_import::resolve_playback_hardware_decode_admission;
use super::playback_preview::{
    observe_playback_video_preroll_with_successor, pump_playback_preview, PlaybackPreviewAdapter,
    PlaybackPreviewPumpOutcome,
};
use super::preview_work_notification::{PreviewWorkRevision, PreviewWorkWatch};
use super::AppState;
use mondrian_platform::{PlaybackThreadScheduling, PlaybackThreadSchedulingStatus};

pub(crate) const HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT: Duration = Duration::from_millis(1);

/// Observer seam for product-neutral Headless GPU execution facts.
///
/// Callbacks execute inside the realtime coordinator. Implementations must be
/// infallible, nonblocking, bounded O(1) fact collection and must never mutate
/// execution order or perform I/O.
pub(crate) trait HeadlessGpuExecutionObserver {
    fn execution_completed(
        &mut self,
        execution: HeadlessViewerGpuExecution,
        disposition: HeadlessGpuExecutionDisposition,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    );

    fn current_output_presented(
        &mut self,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    );

    fn successor_preparation(&mut self, ready: bool);

    #[cfg(test)]
    fn av_activation_readiness(&mut self, _pcm_ready: bool, _video_ready: bool) {}

    /// Separate the clock tick that enters Ended from the final still delivery.
    #[cfg(test)]
    fn video_clock_ended(
        &mut self,
        _observed_at: Instant,
        _settled_at: Instant,
        _preview: &HeadlessPreviewRuntime,
    ) {
    }

    #[cfg(test)]
    fn gpu_candidate_started(&mut self, _preview: &HeadlessPreviewRuntime) {}

    /// Semantic publication can precede the physical submission callback.
    #[cfg(test)]
    fn gpu_demand_presented(&mut self, _demand: mondrian_playback::FrameDemandIdentity) {}
}

/// Physical disposition of one completed Headless GPU execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum HeadlessGpuExecutionDisposition {
    PublishedCurrent,
    PreparedSuccessor,
    Released,
    TerminalRejected(mondrian_playback::FrameDeliveryKind),
}

/// Readiness sample for one exact pre-advance consumer intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct HeadlessPreviewSample {
    pub(crate) current_gpu_ready: bool,
    pub(crate) stale_output_available: bool,
    pub(crate) unavailable: bool,
}

/// Result of advancing one exact realtime playback interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadlessRealtimeIntervalOutcome {
    Advanced {
        epoch: mondrian_playback::PlaybackEpoch,
        frame: i64,
        sample: HeadlessPreviewSample,
    },
    NaturalEnd {
        terminal_frame: i64,
    },
}

/// Owner-observed cold setup, separate from accepted realtime intervals.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct HeadlessStoppedPicturePreparation {
    pub(crate) epoch: u64,
    pub(crate) quality_revision: u64,
    pub(crate) frame: i64,
    pub(crate) elapsed_us: u64,
    pub(crate) exact_physical_picture_ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadlessGpuCandidateStatus {
    Ready,
    QueuedReady,
    PresentedDegraded,
    InFlight,
    Loading,
    Backpressured,
    DroppedLate,
    Unavailable,
}

impl HeadlessGpuCandidateStatus {
    pub(crate) fn requires_bounded_wait(self) -> bool {
        matches!(
            self,
            Self::QueuedReady | Self::InFlight | Self::Backpressured | Self::Unavailable
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeadlessGpuCandidateIntent {
    pub(crate) epoch: mondrian_playback::PlaybackEpoch,
    pub(crate) quality_revision: u64,
    pub(crate) frame: i64,
    pub(crate) pending_demand: Option<mondrian_playback::FrameDemandIdentity>,
}

impl HeadlessGpuCandidateIntent {
    pub(crate) fn from_state(state: &AppState) -> Self {
        let playback = state.playback_engine.snapshot();
        Self {
            epoch: playback.epoch,
            quality_revision: playback.quality_revision,
            frame: playback.position.frame,
            pending_demand: state.pending_playback_frame_demand_identity(),
        }
    }

    fn same_coordinate(self, other: Self) -> bool {
        self.epoch == other.epoch
            && self.quality_revision == other.quality_revision
            && self.frame == other.frame
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadlessGpuCandidateBindingState {
    Attempted,
    Satisfied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeadlessGpuCandidateBinding {
    pub(crate) intent: HeadlessGpuCandidateIntent,
    pub(crate) state: HeadlessGpuCandidateBindingState,
}

impl HeadlessGpuCandidateBinding {
    pub(crate) fn covers_current(self, current: HeadlessGpuCandidateIntent) -> bool {
        if self.intent == current {
            return true;
        }
        self.state == HeadlessGpuCandidateBindingState::Satisfied
            && self.intent.same_coordinate(current)
            && self.intent.pending_demand.is_some()
            && current.pending_demand.is_none()
    }

    fn satisfies(self, sampled: HeadlessGpuCandidateIntent) -> bool {
        self.state == HeadlessGpuCandidateBindingState::Satisfied && self.covers_current(sampled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadlessGpuCandidateBindingUpdate {
    AttemptedIntent,
    SatisfiedIntent,
    RetryCurrentIntent,
    Preserve,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeadlessGpuCandidateOutputBindingUpdate {
    Gpu(super::preview_execution::PreviewOutputKey),
    NonGpu,
    Preserve,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeadlessGpuCandidateOutputBinding {
    Gpu(super::preview_execution::PreviewOutputKey),
    NonGpu,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeadlessGpuCandidateAttempt {
    pub(crate) status: HeadlessGpuCandidateStatus,
    pub(crate) binding: HeadlessGpuCandidateBindingUpdate,
    pub(crate) output_binding: HeadlessGpuCandidateOutputBindingUpdate,
    pub(crate) completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
}

fn completed_headless_candidate_sample(
    attempt: &HeadlessGpuCandidateAttempt,
    sampled_intent: HeadlessGpuCandidateIntent,
    stale_output_available: bool,
) -> Option<HeadlessPreviewSample> {
    (sampled_intent.pending_demand.is_some()
        && attempt.completed_demand == sampled_intent.pending_demand
        && matches!(
            attempt.status,
            HeadlessGpuCandidateStatus::Ready | HeadlessGpuCandidateStatus::QueuedReady
        )
        && attempt.binding == HeadlessGpuCandidateBindingUpdate::SatisfiedIntent)
        .then_some(HeadlessPreviewSample {
            current_gpu_ready: true,
            stale_output_available,
            unavailable: false,
        })
}

fn ready_headless_candidate_binding(
    attempted_intent: HeadlessGpuCandidateIntent,
    completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
) -> HeadlessGpuCandidateBindingUpdate {
    match attempted_intent.pending_demand {
        Some(pending_demand) if completed_demand == Some(pending_demand) => {
            HeadlessGpuCandidateBindingUpdate::SatisfiedIntent
        }
        Some(_) => HeadlessGpuCandidateBindingUpdate::RetryCurrentIntent,
        None => HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
    }
}

pub(crate) fn apply_headless_candidate_binding(
    binding: &mut Option<HeadlessGpuCandidateBinding>,
    attempted_intent: HeadlessGpuCandidateIntent,
    update: HeadlessGpuCandidateBindingUpdate,
) {
    match update {
        HeadlessGpuCandidateBindingUpdate::AttemptedIntent => {
            *binding = Some(HeadlessGpuCandidateBinding {
                intent: attempted_intent,
                state: HeadlessGpuCandidateBindingState::Attempted,
            });
        }
        HeadlessGpuCandidateBindingUpdate::SatisfiedIntent => {
            if attempted_intent.pending_demand.is_none()
                && let Some(existing) = binding.as_mut()
                && existing.intent.same_coordinate(attempted_intent)
                && existing.intent.pending_demand.is_some()
            {
                // Preview delivery can consume the exact demand between the
                // attempt and the physical-current observation. Preserve the
                // sampled identity while upgrading its proof; replacing it
                // with pending=None would make the already-completed picture
                // impossible to attribute to its pre-clock opportunity.
                existing.state = HeadlessGpuCandidateBindingState::Satisfied;
                return;
            }
            *binding = Some(HeadlessGpuCandidateBinding {
                intent: attempted_intent,
                state: HeadlessGpuCandidateBindingState::Satisfied,
            });
        }
        HeadlessGpuCandidateBindingUpdate::RetryCurrentIntent => *binding = None,
        HeadlessGpuCandidateBindingUpdate::Preserve => {}
    }
}

pub(crate) fn apply_headless_candidate_output_binding(
    output_binding: &mut Option<HeadlessGpuCandidateOutputBinding>,
    update: HeadlessGpuCandidateOutputBindingUpdate,
) {
    match update {
        HeadlessGpuCandidateOutputBindingUpdate::Gpu(key) => {
            *output_binding = Some(HeadlessGpuCandidateOutputBinding::Gpu(key));
        }
        HeadlessGpuCandidateOutputBindingUpdate::NonGpu => {
            *output_binding = Some(HeadlessGpuCandidateOutputBinding::NonGpu);
        }
        HeadlessGpuCandidateOutputBindingUpdate::Preserve => {}
    }
}

pub(crate) fn headless_candidate_is_ready_for_sample(
    status: HeadlessGpuCandidateStatus,
    binding: Option<HeadlessGpuCandidateBinding>,
    sampled_intent: HeadlessGpuCandidateIntent,
    output_binding_matches: bool,
) -> bool {
    matches!(
        status,
        HeadlessGpuCandidateStatus::Ready | HeadlessGpuCandidateStatus::QueuedReady
    ) && binding.is_some_and(|binding| binding.satisfies(sampled_intent))
        && output_binding_matches
}

pub(crate) fn headless_candidate_may_prepare_successor(
    status: HeadlessGpuCandidateStatus,
    can_prepare_after_late: impl FnOnce() -> bool,
) -> bool {
    matches!(
        status,
        HeadlessGpuCandidateStatus::Ready
            | HeadlessGpuCandidateStatus::QueuedReady
            | HeadlessGpuCandidateStatus::PresentedDegraded
            | HeadlessGpuCandidateStatus::InFlight
    ) || (status == HeadlessGpuCandidateStatus::DroppedLate && can_prepare_after_late())
}

pub(crate) fn should_attempt_headless_gpu_candidate(
    status: HeadlessGpuCandidateStatus,
    candidate_binding: Option<HeadlessGpuCandidateBinding>,
    current_intent: HeadlessGpuCandidateIntent,
    pump_outcome: PlaybackPreviewPumpOutcome,
) -> bool {
    let preview_progress = pump_outcome.visible_change
        || pump_outcome.transport_change
        || pump_outcome.candidate_retry_required;
    let binding_covers_current =
        candidate_binding.is_some_and(|binding| binding.covers_current(current_intent));
    match status {
        HeadlessGpuCandidateStatus::Ready => {
            !binding_covers_current || pump_outcome.candidate_retry_required
        }
        HeadlessGpuCandidateStatus::QueuedReady | HeadlessGpuCandidateStatus::InFlight => true,
        HeadlessGpuCandidateStatus::Loading => !binding_covers_current || preview_progress,
        HeadlessGpuCandidateStatus::Backpressured | HeadlessGpuCandidateStatus::Unavailable => true,
        HeadlessGpuCandidateStatus::PresentedDegraded => {
            !binding_covers_current || current_intent.pending_demand.is_some()
        }
        HeadlessGpuCandidateStatus::DroppedLate => current_intent.pending_demand.is_some(),
    }
}

pub(crate) fn headless_candidate_output_binding_matches(
    binding: Option<&HeadlessGpuCandidateOutputBinding>,
    preview: &HeadlessPreviewRuntime,
) -> bool {
    match binding {
        Some(HeadlessGpuCandidateOutputBinding::Gpu(key)) => preview.has_gpu_output_for_key(key),
        Some(HeadlessGpuCandidateOutputBinding::NonGpu) => true,
        None => false,
    }
}

pub(crate) fn headless_preview_wait_budget(
    deadline: Instant,
    now: Instant,
    needs_follow_up_poll: bool,
) -> Option<Duration> {
    if needs_follow_up_poll {
        return None;
    }
    let max_wait = deadline
        .saturating_duration_since(now)
        .min(HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT);
    (!max_wait.is_zero()).then_some(max_wait)
}

pub(crate) fn wait_for_headless_preview_revision(
    watch: &PreviewWorkWatch,
    drain_target_revision: PreviewWorkRevision,
    deadline: Instant,
    needs_follow_up_poll: bool,
) {
    if let Some(max_wait) =
        headless_preview_wait_budget(deadline, Instant::now(), needs_follow_up_poll)
    {
        // Windows address-wait timeouts are quantized by the system clock.
        // A one-millisecond timeout can consume a whole 60 Hz frame. The
        // Window adapter already uses high-resolution deadline pacing; give
        // the bounded Headless poll the same precision. Revisions are a
        // level predicate, so a completion published during the timer wait
        // remains available to the next bounded poll.
        #[cfg(windows)]
        {
            if watch.revision() != drain_target_revision
                || super::viewer_gpu_device_progress::wait_with_high_resolution_timer(max_wait)
            {
                return;
            }
        }
        let _ = watch.wait_for_change(drain_target_revision, max_wait);
    }
}

/// Bind one Preview Runtime to the exact GPU Adapter that supplies its decoder admission.
pub(crate) fn configure_headless_gpu_decode_admission(
    preview: &HeadlessPreviewRuntime,
    gpu: &mut HeadlessViewerGpuAdapter,
) -> anyhow::Result<()> {
    gpu.install_completion_waker(preview.work_watch().completion_waker());
    let admission = resolve_playback_hardware_decode_admission(&gpu.native_import_support());
    tracing::debug!(?admission, native_import_support = ?gpu.native_import_support(), "bind Headless renderer-qualified decoder admission");
    preview
        .set_renderer_hardware_decode_admission(admission, gpu.native_decode_device_root())
        .context("bind Headless Preview to the renderer-qualified decoder device")
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
struct HeadlessStageCpuSample {
    wall_us: u64,
    /// Includes the native query overhead bracketing this wall-clock sample.
    thread_cpu_us: u64,
    probe_setup_us: u64,
    probe_finish_us: u64,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(crate) struct HeadlessRealtimeStageTiming {
    observations: u64,
    max_us: u64,
    above_5ms: u64,
    above_20ms: u64,
    above_frame_interval: u64,
    cpu_probe_observations: u64,
    cpu_probe_errors: u64,
    /// CPU and wall time from the same invocation, never independent maxima.
    slowest_cpu_sample: Option<HeadlessStageCpuSample>,
}

impl HeadlessRealtimeStageTiming {
    fn observe(&mut self, duration: Duration, frame_period_ns: Option<u128>) {
        self.observations = self.observations.saturating_add(1);
        let elapsed_us = duration.as_micros().min(u128::from(u64::MAX)) as u64;
        self.max_us = self.max_us.max(elapsed_us);
        self.above_5ms = self.above_5ms.saturating_add(u64::from(elapsed_us > 5_000));
        self.above_20ms = self.above_20ms.saturating_add(u64::from(elapsed_us > 20_000));
        self.above_frame_interval = self.above_frame_interval.saturating_add(u64::from(
            frame_period_ns.is_some_and(|period| duration.as_nanos() > period),
        ));
    }

    fn merge(&mut self, interval: Self) {
        self.observations = self.observations.saturating_add(interval.observations);
        self.max_us = self.max_us.max(interval.max_us);
        self.above_5ms = self.above_5ms.saturating_add(interval.above_5ms);
        self.above_20ms = self.above_20ms.saturating_add(interval.above_20ms);
        self.above_frame_interval =
            self.above_frame_interval.saturating_add(interval.above_frame_interval);
        self.cpu_probe_observations =
            self.cpu_probe_observations.saturating_add(interval.cpu_probe_observations);
        self.cpu_probe_errors = self.cpu_probe_errors.saturating_add(interval.cpu_probe_errors);
        if let Some(sample) = interval.slowest_cpu_sample {
            self.retain_cpu_sample(sample);
        }
    }

    fn retain_cpu_sample(&mut self, sample: HeadlessStageCpuSample) {
        if self.slowest_cpu_sample.is_none_or(|previous| sample.wall_us > previous.wall_us) {
            self.slowest_cpu_sample = Some(sample);
        }
    }
}

#[cfg(target_os = "macos")]
fn headless_playback_cpu_diagnostics_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MONDRIAN_PLAYBACK_CPU_DIAGNOSTICS").is_ok_and(|value| value == "1")
    })
}

#[cfg(target_os = "macos")]
fn headless_playback_cpu_observation() -> (
    Result<
        mondrian_platform::MacPlaybackThreadObservation,
        mondrian_platform::PlaybackThreadSchedulingError,
    >,
    u64,
) {
    let started = Instant::now();
    let observation = mondrian_platform::observe_macos_playback_thread();
    (
        observation,
        started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
    )
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
struct HeadlessRealtimeIntervalTiming {
    /// Engine-derived budget for this interval; absent before any observation.
    frame_period_ns: Option<u128>,
    /// Time outside the coordinator since the preceding interval returned.
    caller_gap: HeadlessRealtimeStageTiming,
    total: HeadlessRealtimeStageTiming,
    audio_pump: HeadlessRealtimeStageTiming,
    clock_advance: HeadlessRealtimeStageTiming,
    preview_pump: HeadlessRealtimeStageTiming,
    candidate: HeadlessRealtimeStageTiming,
    successor: HeadlessRealtimeStageTiming,
    lookahead: HeadlessRealtimeStageTiming,
    wait: HeadlessRealtimeStageTiming,
}

impl HeadlessRealtimeIntervalTiming {
    fn for_engine(engine: &mondrian_playback::PlaybackEngine) -> anyhow::Result<Self> {
        Ok(Self {
            frame_period_ns: Some(engine.frame_period()?.as_nanos()),
            ..Self::default()
        })
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(crate) struct HeadlessRealtimeCoordinatorTiming {
    pub(crate) intervals: u64,
    pub(crate) stale_intervals: u64,
    pub(crate) candidate_attempts: u64,
    pub(crate) stale_without_candidate_attempt: u64,
    pub(crate) stale_after_candidate_attempt: u64,
    pub(crate) advanced_frames: u64,
    pub(crate) non_unit_frame_advances: u64,
    pub(crate) maximum_frame_advance: u64,
    pub(crate) stale_bursts: u64,
    pub(crate) max_consecutive_stale: u64,
    last_interval: HeadlessRealtimeIntervalTiming,
    stale_candidate_status: HeadlessRealtimeCandidateStatusCounts,
    #[serde(skip)]
    current_consecutive_stale: u64,
    caller_gap: HeadlessRealtimeStageTiming,
    total: HeadlessRealtimeStageTiming,
    audio_pump: HeadlessRealtimeStageTiming,
    clock_advance: HeadlessRealtimeStageTiming,
    preview_pump: HeadlessRealtimeStageTiming,
    candidate: HeadlessRealtimeStageTiming,
    successor: HeadlessRealtimeStageTiming,
    lookahead: HeadlessRealtimeStageTiming,
    wait: HeadlessRealtimeStageTiming,
}

impl HeadlessRealtimeCoordinatorTiming {
    #[cfg(test)]
    fn begin_observation_window(&mut self) {
        *self = Self::default();
    }

    fn record_interval(
        &mut self,
        sample: HeadlessPreviewSample,
        candidate_status: HeadlessGpuCandidateStatus,
        attempted_before_boundary: bool,
        advanced_frames: u64,
        interval: HeadlessRealtimeIntervalTiming,
    ) {
        self.last_interval = interval;
        self.intervals = self.intervals.saturating_add(1);
        self.candidate_attempts =
            self.candidate_attempts.saturating_add(interval.candidate.observations);
        self.advanced_frames = self.advanced_frames.saturating_add(advanced_frames);
        self.non_unit_frame_advances =
            self.non_unit_frame_advances.saturating_add(u64::from(advanced_frames != 1));
        self.maximum_frame_advance = self.maximum_frame_advance.max(advanced_frames);
        if sample.current_gpu_ready {
            self.current_consecutive_stale = 0;
        } else {
            self.stale_intervals = self.stale_intervals.saturating_add(1);
            self.current_consecutive_stale = self.current_consecutive_stale.saturating_add(1);
            if self.current_consecutive_stale == 1 {
                self.stale_bursts = self.stale_bursts.saturating_add(1);
            }
            self.max_consecutive_stale =
                self.max_consecutive_stale.max(self.current_consecutive_stale);
            if !attempted_before_boundary {
                self.stale_without_candidate_attempt =
                    self.stale_without_candidate_attempt.saturating_add(1);
            } else {
                self.stale_after_candidate_attempt =
                    self.stale_after_candidate_attempt.saturating_add(1);
            }
            self.stale_candidate_status.record(candidate_status);
        }
        self.total.merge(interval.total);
        self.caller_gap.merge(interval.caller_gap);
        self.audio_pump.merge(interval.audio_pump);
        self.clock_advance.merge(interval.clock_advance);
        self.preview_pump.merge(interval.preview_pump);
        self.candidate.merge(interval.candidate);
        self.successor.merge(interval.successor);
        self.lookahead.merge(interval.lookahead);
        self.wait.merge(interval.wait);
    }

    #[cfg(all(test, feature = "validation"))]
    pub(crate) fn professional_observation(self) -> ProfessionalVideoCoordinatorObservation {
        ProfessionalVideoCoordinatorObservation {
            intervals: self.intervals,
            stale_intervals: self.stale_intervals,
            candidate_attempts: self.candidate_attempts,
            stale_without_candidate_attempt: self.stale_without_candidate_attempt,
            stale_after_candidate_attempt: self.stale_after_candidate_attempt,
            advanced_frames: self.advanced_frames,
            non_unit_frame_advances: self.non_unit_frame_advances,
            maximum_frame_advance: self.maximum_frame_advance,
            stale_bursts: self.stale_bursts,
            max_consecutive_stale: self.max_consecutive_stale,
            stale_ready: self.stale_candidate_status.ready,
            stale_queued_ready: self.stale_candidate_status.queued_ready,
            stale_presented_degraded: self.stale_candidate_status.presented_degraded,
            stale_in_flight: self.stale_candidate_status.in_flight,
            stale_loading: self.stale_candidate_status.loading,
            stale_backpressured: self.stale_candidate_status.backpressured,
            stale_dropped_late: self.stale_candidate_status.dropped_late,
            stale_unavailable: self.stale_candidate_status.unavailable,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
struct HeadlessRealtimeCandidateStatusCounts {
    ready: u64,
    queued_ready: u64,
    presented_degraded: u64,
    in_flight: u64,
    loading: u64,
    backpressured: u64,
    dropped_late: u64,
    unavailable: u64,
}

impl HeadlessRealtimeCandidateStatusCounts {
    fn record(&mut self, status: HeadlessGpuCandidateStatus) {
        let counter = match status {
            HeadlessGpuCandidateStatus::Ready => &mut self.ready,
            HeadlessGpuCandidateStatus::QueuedReady => &mut self.queued_ready,
            HeadlessGpuCandidateStatus::PresentedDegraded => &mut self.presented_degraded,
            HeadlessGpuCandidateStatus::InFlight => &mut self.in_flight,
            HeadlessGpuCandidateStatus::Loading => &mut self.loading,
            HeadlessGpuCandidateStatus::Backpressured => &mut self.backpressured,
            HeadlessGpuCandidateStatus::DroppedLate => &mut self.dropped_late,
            HeadlessGpuCandidateStatus::Unavailable => &mut self.unavailable,
        };
        *counter = counter.saturating_add(1);
    }
}

#[derive(Debug)]
struct HeadlessRealtimePlaybackDriver {
    absolute_deadline: Option<Instant>,
    last_interval_finished_at: Option<Instant>,
    thread_scheduling: PlaybackThreadScheduling,
    candidate_binding: Option<HeadlessGpuCandidateBinding>,
    candidate_output_binding: Option<HeadlessGpuCandidateOutputBinding>,
    candidate_status: HeadlessGpuCandidateStatus,
    boundary_picture: Option<HeadlessBoundaryPicture>,
    prepared_successor_intent: Option<super::preview_execution::PreviewPlaybackIntent>,
    timing: HeadlessRealtimeCoordinatorTiming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeadlessBoundaryPicture {
    epoch: mondrian_playback::PlaybackEpoch,
    frame: i64,
    outcome: HeadlessBoundaryPictureOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadlessBoundaryPictureOutcome {
    Presented(HeadlessPreviewSample),
    Terminal(HeadlessGpuCandidateStatus),
}

impl HeadlessRealtimePlaybackDriver {
    fn with_absolute_deadline(absolute_deadline: Option<Instant>) -> anyhow::Result<Self> {
        let mut thread_scheduling = PlaybackThreadScheduling::default();
        let scheduling_status = thread_scheduling
            .synchronize(true)
            .context("enter native playback thread scheduling class")?;
        #[cfg(target_os = "windows")]
        anyhow::ensure!(
            scheduling_status == PlaybackThreadSchedulingStatus::Active,
            "Windows Headless realtime playback did not enter the native multimedia scheduling class"
        );
        #[cfg(not(target_os = "windows"))]
        let _ = scheduling_status;
        Ok(Self {
            absolute_deadline,
            last_interval_finished_at: None,
            thread_scheduling,
            candidate_binding: None,
            candidate_output_binding: None,
            candidate_status: HeadlessGpuCandidateStatus::Loading,
            boundary_picture: None,
            prepared_successor_intent: None,
            timing: HeadlessRealtimeCoordinatorTiming::default(),
        })
    }

    fn finish(mut self) -> anyhow::Result<HeadlessRealtimeCoordinatorTiming> {
        let scheduling_status = self
            .thread_scheduling
            .synchronize(false)
            .context("leave native playback thread scheduling class")?;
        anyhow::ensure!(
            scheduling_status == PlaybackThreadSchedulingStatus::Inactive,
            "Headless realtime playback did not leave its native thread scheduling class"
        );
        Ok(self.timing)
    }

    fn abort(mut self) {
        let _ = self.thread_scheduling.synchronize(false);
    }

    fn reset_candidate_reconciliation(&mut self) {
        self.candidate_binding = None;
        self.candidate_output_binding = None;
        self.candidate_status = HeadlessGpuCandidateStatus::Loading;
        self.boundary_picture = None;
    }

    fn sample(
        &self,
        sampled_intent: HeadlessGpuCandidateIntent,
        preview: &HeadlessPreviewRuntime,
    ) -> HeadlessPreviewSample {
        let output_binding_matches = headless_candidate_output_binding_matches(
            self.candidate_output_binding.as_ref(),
            preview,
        );
        HeadlessPreviewSample {
            current_gpu_ready: headless_candidate_is_ready_for_sample(
                self.candidate_status,
                self.candidate_binding,
                sampled_intent,
                output_binding_matches,
            ),
            stale_output_available: preview.has_retained_gpu_output(),
            unavailable: self.candidate_status == HeadlessGpuCandidateStatus::Unavailable,
        }
    }

    fn retain_boundary_attempt(
        &mut self,
        attempted_intent: HeadlessGpuCandidateIntent,
        attempt: &HeadlessGpuCandidateAttempt,
        stale_output_available: bool,
    ) {
        if let Some(sample) =
            completed_headless_candidate_sample(attempt, attempted_intent, stale_output_available)
        {
            self.boundary_picture = Some(HeadlessBoundaryPicture {
                epoch: attempted_intent.epoch,
                frame: attempted_intent.frame,
                outcome: HeadlessBoundaryPictureOutcome::Presented(sample),
            });
            return;
        }

        if attempted_intent.pending_demand.is_some()
            && matches!(
                attempt.status,
                HeadlessGpuCandidateStatus::DroppedLate | HeadlessGpuCandidateStatus::Unavailable
            )
        {
            self.retain_boundary_terminal(attempted_intent, attempt.status, stale_output_available);
        }
    }

    fn retain_boundary_terminal(
        &mut self,
        intent: HeadlessGpuCandidateIntent,
        status: HeadlessGpuCandidateStatus,
        stale_output_available: bool,
    ) {
        let outcome = if status == HeadlessGpuCandidateStatus::DroppedLate && stale_output_available
        {
            HeadlessBoundaryPictureOutcome::Presented(HeadlessPreviewSample {
                current_gpu_ready: false,
                stale_output_available: true,
                unavailable: false,
            })
        } else {
            HeadlessBoundaryPictureOutcome::Terminal(status)
        };
        self.boundary_picture =
            Some(HeadlessBoundaryPicture { epoch: intent.epoch, frame: intent.frame, outcome });
    }

    fn take_boundary_picture(
        &mut self,
        epoch: mondrian_playback::PlaybackEpoch,
        frame: i64,
    ) -> Option<HeadlessBoundaryPictureOutcome> {
        self.boundary_picture
            .take()
            .filter(|picture| picture.epoch == epoch && picture.frame == frame)
            .map(|picture| picture.outcome)
    }
}

/// Fixed-size owner-derived facts captured only outside realtime residency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct HeadlessEnduranceOwnerSnapshot {
    playback_pending: u64,
    other_queue_depth: u64,
    owned_resource_units: u64,
    gpu_device_losses: u64,
    gpu_fatal_errors: u64,
    other_fatal_errors: u64,
    app_background: AppBackgroundEnduranceSnapshot,
    fatal_error_total: u64,
    owner_capture_failed: bool,
}

/// Consuming closure facts that can only be produced after the owner group ran
/// every synchronous shutdown path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeadlessEnduranceShutdownProjection {
    pub(crate) playback_owner_consumed: bool,
    pub(crate) preview_closed: bool,
    pub(crate) audio_closed: bool,
    pub(crate) app_residual_owners_closed: bool,
    pub(crate) app_background: Option<AppBackgroundEnduranceSnapshot>,
    pub(crate) gpu_closed: bool,
    pub(crate) gpu_device_losses: u64,
    pub(crate) gpu_fatal_errors: u64,
    pub(crate) transport_shutdown_failed: bool,
}

impl HeadlessEnduranceOwnerSnapshot {
    pub(crate) const fn playback_pending(self) -> u64 {
        self.playback_pending
    }

    pub(crate) const fn other_queue_depth(self) -> u64 {
        self.other_queue_depth
    }

    pub(crate) const fn owned_resource_units(self) -> u64 {
        self.owned_resource_units
    }

    pub(crate) const fn gpu_device_losses(self) -> u64 {
        self.gpu_device_losses
    }

    pub(crate) const fn fatal_errors(self) -> u64 {
        self.fatal_error_total
    }

    #[cfg(test)]
    pub(crate) const fn test_fixture(
        playback_pending: u64,
        other_queue_depth: u64,
        owned_resource_units: u64,
        gpu_device_losses: u64,
        fatal_errors: u64,
    ) -> Self {
        Self {
            playback_pending,
            other_queue_depth,
            owned_resource_units,
            gpu_device_losses,
            gpu_fatal_errors: 0,
            other_fatal_errors: fatal_errors,
            app_background: AppBackgroundEnduranceSnapshot {
                audio_idle_warmup: super::endurance_shutdown::AppBackgroundDomainSnapshot {
                    queue_depth: 0,
                    owned_resource_units: 0,
                    cumulative_failures: 0,
                    worker_health_failures: 0,
                },
                media_import: super::endurance_shutdown::AppBackgroundDomainSnapshot {
                    queue_depth: 0,
                    owned_resource_units: 0,
                    cumulative_failures: 0,
                    worker_health_failures: 0,
                },
                media_asset_mutation: super::endurance_shutdown::AppBackgroundDomainSnapshot {
                    queue_depth: 0,
                    owned_resource_units: 0,
                    cumulative_failures: 0,
                    worker_health_failures: 0,
                },
                visual_tracking: super::endurance_shutdown::AppBackgroundDomainSnapshot {
                    queue_depth: 0,
                    owned_resource_units: 0,
                    cumulative_failures: 0,
                    worker_health_failures: 0,
                },
                proxy_generation: super::endurance_shutdown::AppBackgroundDomainSnapshot {
                    queue_depth: 0,
                    owned_resource_units: 0,
                    cumulative_failures: 0,
                    worker_health_failures: 0,
                },
                infrastructure: super::endurance_shutdown::AppBackgroundDomainSnapshot {
                    queue_depth: 0,
                    owned_resource_units: 0,
                    cumulative_failures: 0,
                    worker_health_failures: 0,
                },
            },
            fatal_error_total: fatal_errors,
            owner_capture_failed: false,
        }
    }

    pub(crate) fn failed_capture() -> Self {
        Self {
            playback_pending: 1,
            other_queue_depth: 1,
            owned_resource_units: 1,
            gpu_device_losses: 0,
            gpu_fatal_errors: 0,
            other_fatal_errors: 0,
            app_background: AppBackgroundEnduranceSnapshot::default(),
            fatal_error_total: 0,
            owner_capture_failed: true,
        }
    }

    /// Project a consuming owner closure without losing pre-shutdown counters.
    pub(crate) fn after_shutdown(
        self,
        closure: HeadlessEnduranceShutdownProjection,
    ) -> Result<Self, String> {
        let terminal_app_background = closure
            .app_background
            .ok_or_else(|| "App background terminal snapshot is unavailable".to_owned())?;
        let app_background = self.app_background.merge_terminal(terminal_app_background);
        let background_totals = app_background.totals()?;
        let app_background_fatal_errors = background_totals
            .cumulative_failures
            .checked_add(background_totals.worker_health_failures)
            .ok_or_else(|| "App background terminal failure count overflowed u64".to_owned())?;
        let closure_failures = [
            !closure.playback_owner_consumed,
            !closure.preview_closed,
            !closure.audio_closed,
            !closure.app_residual_owners_closed,
            !closure.gpu_closed,
            self.owner_capture_failed,
        ]
        .into_iter()
        .try_fold(0_u64, |total, failed| total.checked_add(u64::from(failed)))
        .ok_or_else(|| "Headless closure failure count overflowed u64".to_owned())?;
        let background_owners_open =
            background_totals.queue_depth != 0 || background_totals.owned_resource_units != 0;
        let unclosed_resource_domains = closure_failures
            .checked_add(u64::from(background_owners_open))
            .ok_or_else(|| "Headless open-domain count overflowed u64".to_owned())?;
        let all_closed = unclosed_resource_domains == 0;
        let other_fatal_errors = self
            .other_fatal_errors
            .checked_add(closure_failures)
            .and_then(|value| value.checked_add(u64::from(closure.transport_shutdown_failed)))
            .ok_or_else(|| "Headless terminal failure count overflowed u64".to_owned())?;
        let gpu_fatal_errors = self.gpu_fatal_errors.max(closure.gpu_fatal_errors);
        let fatal_error_total = gpu_fatal_errors
            .checked_add(other_fatal_errors)
            .and_then(|value| value.checked_add(app_background_fatal_errors))
            .ok_or_else(|| "Headless total terminal failure count overflowed u64".to_owned())?;
        Ok(Self {
            playback_pending: if all_closed {
                0
            } else {
                self.playback_pending.max(1)
            },
            other_queue_depth: if all_closed {
                0
            } else {
                self.other_queue_depth.max(1)
            },
            owned_resource_units: if all_closed {
                0
            } else {
                self.owned_resource_units.max(unclosed_resource_domains)
            },
            gpu_device_losses: self.gpu_device_losses.max(closure.gpu_device_losses),
            gpu_fatal_errors,
            other_fatal_errors,
            app_background,
            fatal_error_total,
            owner_capture_failed: self.owner_capture_failed,
        })
    }

    /// Retain every known counter and fail closed when terminal projection
    /// cannot be completed after the execution owners have been consumed.
    pub(crate) fn fail_closed_after_shutdown(
        self,
        closure: HeadlessEnduranceShutdownProjection,
    ) -> Self {
        let app_background = closure.app_background.map_or(self.app_background, |terminal| {
            merge_background_fail_closed(self.app_background, terminal)
        });
        let closure_failures = [
            !closure.playback_owner_consumed,
            !closure.preview_closed,
            !closure.audio_closed,
            !closure.app_residual_owners_closed,
            !closure.gpu_closed,
            self.owner_capture_failed,
        ]
        .into_iter()
        .fold(0_u64, |total, failed| {
            total.saturating_add(u64::from(failed))
        });
        let other_fatal_errors = self
            .other_fatal_errors
            .saturating_add(closure_failures)
            .saturating_add(u64::from(closure.transport_shutdown_failed))
            .saturating_add(1);
        let gpu_fatal_errors = self.gpu_fatal_errors.max(closure.gpu_fatal_errors);
        let fatal_error_total = self
            .fatal_error_total
            .max(
                gpu_fatal_errors
                    .saturating_add(other_fatal_errors)
                    .saturating_add(saturating_background_failure_total(app_background)),
            )
            .max(1);
        let minimum_open_resources = closure_failures.saturating_add(1);
        Self {
            playback_pending: self.playback_pending.max(1),
            other_queue_depth: self.other_queue_depth.max(1),
            owned_resource_units: self.owned_resource_units.max(minimum_open_resources),
            gpu_device_losses: self.gpu_device_losses.max(closure.gpu_device_losses),
            gpu_fatal_errors,
            other_fatal_errors,
            app_background,
            fatal_error_total,
            owner_capture_failed: self.owner_capture_failed,
        }
    }
}

fn merge_background_fail_closed(
    running: AppBackgroundEnduranceSnapshot,
    terminal: AppBackgroundEnduranceSnapshot,
) -> AppBackgroundEnduranceSnapshot {
    AppBackgroundEnduranceSnapshot {
        audio_idle_warmup: merge_background_domain_fail_closed(
            running.audio_idle_warmup,
            terminal.audio_idle_warmup,
        ),
        media_import: merge_background_domain_fail_closed(
            running.media_import,
            terminal.media_import,
        ),
        media_asset_mutation: merge_background_domain_fail_closed(
            running.media_asset_mutation,
            terminal.media_asset_mutation,
        ),
        visual_tracking: merge_background_domain_fail_closed(
            running.visual_tracking,
            terminal.visual_tracking,
        ),
        proxy_generation: merge_background_domain_fail_closed(
            running.proxy_generation,
            terminal.proxy_generation,
        ),
        infrastructure: merge_background_domain_fail_closed(
            running.infrastructure,
            terminal.infrastructure,
        ),
    }
}

fn merge_background_domain_fail_closed(
    running: AppBackgroundDomainSnapshot,
    terminal: AppBackgroundDomainSnapshot,
) -> AppBackgroundDomainSnapshot {
    AppBackgroundDomainSnapshot {
        queue_depth: running.queue_depth.max(terminal.queue_depth),
        owned_resource_units: running.owned_resource_units.max(terminal.owned_resource_units),
        cumulative_failures: running.cumulative_failures.max(terminal.cumulative_failures),
        worker_health_failures: running.worker_health_failures.max(terminal.worker_health_failures),
    }
}

fn saturating_background_failure_total(snapshot: AppBackgroundEnduranceSnapshot) -> u64 {
    [
        snapshot.audio_idle_warmup,
        snapshot.media_import,
        snapshot.media_asset_mutation,
        snapshot.visual_tracking,
        snapshot.proxy_generation,
        snapshot.infrastructure,
    ]
    .into_iter()
    .fold(0_u64, |total, domain| {
        total
            .saturating_add(domain.cumulative_failures)
            .saturating_add(domain.worker_health_failures)
    })
}

/// One correctly paired Preview/GPU/driver lifetime for Headless realtime work.
pub(crate) struct HeadlessRealtimePlaybackSession {
    preview: HeadlessPreviewRuntime,
    gpu: HeadlessViewerGpuAdapter,
    driver: Option<HeadlessRealtimePlaybackDriver>,
    settled_picture: Option<HeadlessSettledPictureEvidence>,
}

/// The only consuming shutdown owner for a paired Headless Preview/GPU session.
///
/// Keeping both owners in one value prevents callers from joining Preview
/// before releasing GPU-retained decoder sources or retiring the GPU device
/// while Preview is still destroying hardware decode sessions.
pub(crate) struct HeadlessRealtimeShutdownOwners {
    preview: HeadlessPreviewRuntime,
    gpu: HeadlessViewerGpuAdapter,
}

/// Typed output of the paired Preview/GPU shutdown protocol.
pub(crate) struct HeadlessRealtimeShutdownEvidence {
    pub(crate) preview: super::preview_runtime::PreviewRuntimeShutdownEvidence,
    pub(crate) gpu: super::viewer_gpu_device_progress::ViewerGpuDeviceProgressShutdownEvidence,
    pub(crate) gpu_preview_dependency_barrier: HeadlessPreviewGpuDependencyBarrierEvidence,
}

impl HeadlessRealtimeShutdownOwners {
    pub(crate) fn preview(&self) -> &HeadlessPreviewRuntime {
        &self.preview
    }

    pub(crate) fn gpu(&self) -> &HeadlessViewerGpuAdapter {
        &self.gpu
    }

    /// Close Preview admission without consuming either half of the pair.
    pub(crate) fn begin_shutdown(&mut self) {
        self.preview.begin_endurance_shutdown();
    }

    /// Consume the pair through its mandatory GPU-to-decoder barrier.
    pub(crate) fn shutdown_until(mut self, deadline: Instant) -> HeadlessRealtimeShutdownEvidence {
        self.begin_shutdown();
        let gpu_preview_dependency_barrier =
            self.gpu.release_preview_decoder_dependencies_until(deadline);
        let preview = self.preview.shutdown_until(deadline);
        let gpu = if preview.all_workers_terminated() {
            self.gpu.shutdown_until(deadline)
        } else {
            self.gpu.quarantine_after_unresolved_preview()
        };
        HeadlessRealtimeShutdownEvidence { preview, gpu, gpu_preview_dependency_barrier }
    }

    /// Preserve the exact pair inside a failed higher-level startup owner.
    pub(crate) fn into_binding_failure(
        self,
        diagnostic: anyhow::Error,
    ) -> HeadlessExecutionStartFailure {
        HeadlessExecutionStartFailure::binding(diagnostic, self.preview, self.gpu)
    }
}

/// Bounded semantic evidence only: no GPU output, native scheduling or worker owner.
struct HeadlessSettledPictureEvidence {
    status: HeadlessGpuCandidateStatus,
    binding: HeadlessGpuCandidateBinding,
    output_key: super::preview_execution::PreviewOutputKey,
}

impl HeadlessSettledPictureEvidence {
    fn capture(driver: &HeadlessRealtimePlaybackDriver) -> Option<Self> {
        let binding = driver.candidate_binding?;
        if !headless_candidate_is_ready_for_sample(
            driver.candidate_status,
            Some(binding),
            binding.intent,
            true,
        ) {
            return None;
        }
        let HeadlessGpuCandidateOutputBinding::Gpu(key) =
            driver.candidate_output_binding.as_ref()?
        else {
            return None;
        };
        Some(Self {
            status: driver.candidate_status,
            binding,
            output_key: key.clone(),
        })
    }

    fn from_prepared(
        status: HeadlessGpuCandidateStatus,
        binding: HeadlessGpuCandidateBinding,
        output_key: super::preview_execution::PreviewOutputKey,
        current: HeadlessGpuCandidateIntent,
        physical_output_matches: bool,
        generation_healthy: bool,
    ) -> Option<Self> {
        headless_candidate_is_ready_for_sample(
            status,
            Some(binding),
            current,
            physical_output_matches && generation_healthy,
        )
        .then_some(Self { status, binding, output_key })
    }

    fn matches(
        &self,
        current: HeadlessGpuCandidateIntent,
        preview_output_matches: bool,
        physical_output_matches: bool,
        generation_healthy: bool,
    ) -> bool {
        headless_candidate_is_ready_for_sample(
            self.status,
            Some(self.binding),
            current,
            preview_output_matches && physical_output_matches && generation_healthy,
        )
    }
}

use super::headless_execution_startup::{startup_panic_diagnostic, HeadlessExecutionStartFailure};

impl HeadlessRealtimePlaybackSession {
    /// Create and bind the default real Headless GPU Adapter.
    pub(crate) fn new() -> Result<Self, HeadlessExecutionStartFailure> {
        let gpu = HeadlessViewerGpuAdapter::new()?;
        Self::with_gpu_adapter(gpu)
    }

    /// Bind an explicitly configured Adapter without entering realtime residency.
    pub(crate) fn with_gpu_adapter(
        gpu: HeadlessViewerGpuAdapter,
    ) -> Result<Self, HeadlessExecutionStartFailure> {
        Self::with_gpu_adapter_and_preview_factory(gpu, HeadlessPreviewRuntime::try_new)
    }

    fn with_gpu_adapter_and_preview_factory(
        gpu: HeadlessViewerGpuAdapter,
        create: impl FnOnce() -> Result<
            HeadlessPreviewRuntime,
            super::preview_runtime::PreviewStartupFailure<
                super::headless_viewer_gpu::HeadlessViewerGpuOutput,
            >,
        >,
    ) -> Result<Self, HeadlessExecutionStartFailure> {
        let preview = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(create)) {
            Ok(Ok(preview)) => preview,
            Ok(Err(failure)) => {
                return Err(HeadlessExecutionStartFailure::partial_preview(
                    failure,
                    Some(gpu),
                ))
            }
            Err(payload) => {
                return Err(HeadlessExecutionStartFailure::adapter(
                    startup_panic_diagnostic(payload),
                    gpu,
                ))
            }
        };
        Self::with_shutdown_owners(preview, gpu)
    }

    /// Bind already-owned Preview/GPU resources while preserving both owners
    /// for an exact consuming shutdown if admission setup fails.
    pub(crate) fn with_shutdown_owners(
        preview: HeadlessPreviewRuntime,
        gpu: HeadlessViewerGpuAdapter,
    ) -> Result<Self, HeadlessExecutionStartFailure> {
        Self::bind(preview, gpu, configure_headless_gpu_decode_admission)
    }

    pub(super) fn bind(
        preview: HeadlessPreviewRuntime,
        mut gpu: HeadlessViewerGpuAdapter,
        bind: impl FnOnce(&HeadlessPreviewRuntime, &mut HeadlessViewerGpuAdapter) -> anyhow::Result<()>,
    ) -> Result<Self, HeadlessExecutionStartFailure> {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| bind(&preview, &mut gpu)))
                .unwrap_or_else(|payload| Err(startup_panic_diagnostic(payload)));
        if let Err(error) = result {
            return Err(HeadlessExecutionStartFailure::binding(error, preview, gpu));
        }
        Ok(Self { preview, gpu, driver: None, settled_picture: None })
    }

    /// The bound Preview owner for setup, diagnostics, and settled operations.
    pub(crate) fn preview(&self) -> anyhow::Result<&HeadlessPreviewRuntime> {
        anyhow::ensure!(
            self.driver.is_none(),
            "Headless Preview setup access is unavailable during realtime residency"
        );
        Ok(&self.preview)
    }

    /// The bound GPU owner for immutable adapter evidence.
    pub(crate) fn gpu(&self) -> anyhow::Result<&HeadlessViewerGpuAdapter> {
        anyhow::ensure!(
            self.driver.is_none(),
            "Headless GPU evidence access is unavailable during realtime residency"
        );
        Ok(&self.gpu)
    }

    /// The bound GPU owner for post-realtime evidence collection.
    pub(crate) fn gpu_mut(&mut self) -> anyhow::Result<&mut HeadlessViewerGpuAdapter> {
        anyhow::ensure!(
            self.driver.is_none(),
            "Headless GPU mutable access is unavailable during realtime residency"
        );
        Ok(&mut self.gpu)
    }

    /// Borrow the exact Preview/GPU pair for setup or settled presentation work.
    pub(crate) fn bound_resources(
        &mut self,
    ) -> anyhow::Result<(&HeadlessPreviewRuntime, &mut HeadlessViewerGpuAdapter)> {
        anyhow::ensure!(
            self.driver.is_none(),
            "Headless Preview/GPU setup access is unavailable during realtime residency"
        );
        Ok((&self.preview, &mut self.gpu))
    }

    /// Retire already submitted frames before a settled resource-policy change.
    /// No frame is admitted and the caller's deadline is never renewed.
    pub(crate) fn settle_gpu_submissions(
        &mut self,
        state: &mut AppState,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.driver.is_none(),
            "GPU settlement requires inactive scheduling"
        );
        let watch = self.preview.work_watch();
        while self.gpu.has_submission_in_flight() {
            anyhow::ensure!(
                Instant::now() < deadline,
                "GPU settlement exceeded recovery deadline"
            );
            let revision = watch.revision();
            drive_headless_gpu_submission(&self.preview, state, &mut self.gpu)?;
            if self.gpu.has_submission_in_flight() {
                wait_for_headless_preview_revision(
                    &watch,
                    revision,
                    deadline.min(Instant::now() + HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT),
                    false,
                );
            }
        }
        Ok(())
    }

    /// Capture the paired execution inventory at a declared observation boundary.
    ///
    /// This is one coordinator-owned atomic/immutable-fact capture envelope, not a claim that the
    /// independent Preview, Audio, and GPU threads share a global linearization
    /// instant. This path does not schedule, pump, or poll phase work; a domain
    /// snapshot may still refresh its own bounded diagnostic cache.
    pub(crate) fn endurance_owner_snapshot(
        &self,
        state: &AppState,
    ) -> anyhow::Result<HeadlessEnduranceOwnerSnapshot> {
        capture_headless_endurance_owner_snapshot(&self.preview, &self.gpu, state)
    }

    /// Complete ordinary stopped Preview setup using this session's exact owners.
    /// This is preparation, never a timed Playback delivery or an Audio Ready proof.
    pub(crate) fn prepare_stopped_picture<O: HeadlessGpuExecutionObserver>(
        &mut self,
        state: &mut AppState,
        observer: &mut O,
        deadline: Instant,
    ) -> anyhow::Result<HeadlessStoppedPicturePreparation> {
        anyhow::ensure!(
            self.driver.is_none(),
            "stopped preparation cannot enter realtime residency"
        );
        anyhow::ensure!(
            !state.is_playing(),
            "stopped preparation requires nonplaying transport"
        );
        // Any prior realtime binding belongs to the old stopped coordinate.
        // Publish a replacement only after this preparation proves the exact
        // current Preview output and its physical GPU owner.
        self.settled_picture = None;
        let started = Instant::now();
        anyhow::ensure!(
            started < deadline,
            "stopped preparation deadline elapsed before admission"
        );
        if state.pending_playback_frame_demand_identity().is_none() {
            let before = HeadlessGpuCandidateIntent::from_state(state);
            // A prior physical output can consume the persistent still demand
            // before a replacement Preview/GPU generation is installed. The
            // Playback Engine owns renewal of that stable-output obligation:
            // idempotent Pause creates one fresh untimed demand without moving
            // epoch, quality, or frame. Reopening code therefore stays an
            // ordinary consumer of the shared stopped-picture coordinator.
            state.pause().context("renew stopped-picture presentation authority")?;
            let renewed = HeadlessGpuCandidateIntent::from_state(state);
            anyhow::ensure!(
                renewed.epoch == before.epoch
                    && renewed.quality_revision == before.quality_revision
                    && renewed.frame == before.frame
                    && renewed.pending_demand.is_some(),
                "stopped-picture authority renewal changed its exact transport identity: before={before:?}, after={renewed:?}"
            );
        }
        let target = HeadlessGpuCandidateIntent::from_state(state);
        let watch = self.preview.work_watch();
        let mut binding = None;
        let mut output_binding = None;
        let mut last_status = HeadlessGpuCandidateStatus::Loading;
        let mut last_pump = PlaybackPreviewPumpOutcome::default();
        loop {
            if Instant::now() >= deadline {
                let current = HeadlessGpuCandidateIntent::from_state(state);
                let physical_output_matches = matches!(
                    output_binding.as_ref(),
                    Some(HeadlessGpuCandidateOutputBinding::Gpu(key))
                        if self.preview.has_gpu_output_for_key(key)
                            && self.gpu.has_current_physical_output_for_key(key)
                );
                anyhow::bail!(
                    "stopped picture preparation exceeded original deadline after {:?}: target={target:?}, current={current:?}, status={last_status:?}, binding={binding:?}, output_binding={output_binding:?}, physical_output_matches={physical_output_matches}, pump={last_pump:?}, exact_preview_output={:?}, gpu_terminal={:?}, preview={:?}, gpu={:?}",
                    started.elapsed(),
                    self.preview.registered_exact_current_gpu_output_key(),
                    self.gpu.device_generation_terminal(),
                    self.preview.diagnostics(),
                    self.gpu.endurance_snapshot(),
                );
            }
            let revision = watch.revision();
            let pump = pump_playback_preview(state, &self.preview);
            let accepted_terminal =
                accepted_headless_terminal_status(target, pump.accepted_delivery);
            let current = HeadlessGpuCandidateIntent::from_state(state);
            anyhow::ensure!(
                !state.is_playing()
                    && current.epoch == target.epoch
                    && current.quality_revision == target.quality_revision
                    && current.frame == target.frame,
                "stopped preparation changed its original transport identity"
            );
            let attempt = execute_headless_gpu_candidate(
                &self.preview,
                state,
                &mut self.gpu,
                observer,
                HeadlessGpuCompletionDeadline::at(deadline),
            )?;
            apply_headless_candidate_binding(&mut binding, current, attempt.binding);
            apply_headless_candidate_output_binding(&mut output_binding, attempt.output_binding);
            let effective_status = accepted_terminal.unwrap_or(attempt.status);
            last_status = attempt.status;
            last_pump = pump;
            let observed = HeadlessGpuCandidateIntent::from_state(state);
            anyhow::ensure!(
                Instant::now() < deadline,
                "stopped picture completed after original preparation deadline"
            );
            anyhow::ensure!(
                self.gpu.device_generation_terminal().is_none(),
                "stopped preparation lost its GPU device"
            );
            let physical = matches!(output_binding.as_ref(), Some(HeadlessGpuCandidateOutputBinding::Gpu(key))
                if self.preview.has_gpu_output_for_key(key) && self.gpu.has_current_physical_output_for_key(key));
            anyhow::ensure!(
                !matches!(
                    effective_status,
                    HeadlessGpuCandidateStatus::Unavailable
                        | HeadlessGpuCandidateStatus::DroppedLate
                ),
                "stopped picture preparation was terminally rejected: {:?}",
                effective_status
            );
            if binding.is_some_and(|value: HeadlessGpuCandidateBinding| value.satisfies(observed))
                && physical
                && !self.gpu.has_submission_in_flight()
            {
                let binding = binding
                    .context("stopped picture readiness omitted its exact candidate binding")?;
                let output_key = match output_binding.as_ref() {
                    Some(HeadlessGpuCandidateOutputBinding::Gpu(key)) => key.clone(),
                    Some(HeadlessGpuCandidateOutputBinding::NonGpu) | None => {
                        anyhow::bail!(
                            "stopped picture readiness omitted its physical GPU output binding"
                        )
                    }
                };
                self.settled_picture = HeadlessSettledPictureEvidence::from_prepared(
                    effective_status,
                    binding,
                    output_key,
                    observed,
                    physical,
                    self.gpu.device_generation_terminal().is_none(),
                );
                anyhow::ensure!(
                    self.settled_picture.is_some(),
                    "stopped picture readiness could not preserve its exact physical binding"
                );
                return Ok(HeadlessStoppedPicturePreparation {
                    epoch: target.epoch.get(),
                    quality_revision: target.quality_revision,
                    frame: target.frame,
                    elapsed_us: started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
                    exact_physical_picture_ready: true,
                });
            }
            wait_for_headless_preview_revision(
                &watch,
                revision,
                deadline,
                pump.needs_follow_up_poll || attempt.status.requires_bounded_wait(),
            );
        }
    }

    /// Enter one fresh realtime residency after the transport starts Playing.
    pub(crate) fn begin_realtime(
        &mut self,
        state: &AppState,
        absolute_deadline: Option<Instant>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.driver.is_none(),
            "Headless realtime playback residency is already active"
        );
        anyhow::ensure!(
            state.is_playing(),
            "Headless realtime playback residency requires Playing transport"
        );
        let mut driver = HeadlessRealtimePlaybackDriver::with_absolute_deadline(absolute_deadline)?;
        if let Some(evidence) = self.settled_picture.take() {
            let current = HeadlessGpuCandidateIntent::from_state(state);
            if evidence.matches(
                current,
                self.preview.has_gpu_output_for_key(&evidence.output_key),
                self.gpu.has_current_physical_output_for_key(&evidence.output_key),
                self.gpu.device_generation_terminal().is_none(),
            ) {
                driver.candidate_status = evidence.status;
                driver.candidate_binding = Some(evidence.binding);
                driver.candidate_output_binding =
                    Some(HeadlessGpuCandidateOutputBinding::Gpu(evidence.output_key));
            }
        }
        self.driver = Some(driver);
        Ok(())
    }

    /// Execute one production A/V interval through the paired coordinator.
    pub(crate) fn run_production_av_interval<O: HeadlessGpuExecutionObserver>(
        &mut self,
        state: &mut AppState,
        observer: &mut O,
        gpu_completion_timeout: Duration,
    ) -> anyhow::Result<HeadlessPreviewSample> {
        let driver = self
            .driver
            .as_mut()
            .context("Headless realtime playback residency is not active")?;
        run_headless_production_av_interval(
            &self.preview,
            state,
            &mut self.gpu,
            observer,
            gpu_completion_timeout,
            driver,
        )
    }

    /// Return the cumulative timing evidence without ending realtime residency.
    pub(crate) fn realtime_timing(&self) -> Option<HeadlessRealtimeCoordinatorTiming> {
        self.driver.as_ref().map(|driver| driver.timing)
    }

    /// Snapshot read-only Preview execution evidence while realtime ownership
    /// remains resident. This does not expose the setup surface or permit a
    /// resource-policy mutation between coordinator intervals.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn realtime_preview_diagnostics(
        &self,
    ) -> anyhow::Result<super::preview_runtime::PreviewDiagnostics> {
        anyhow::ensure!(
            self.driver.is_some(),
            "Headless realtime playback residency is not active"
        );
        Ok(self.preview.diagnostics())
    }

    /// Start a fresh telemetry window without changing realtime ownership or
    /// transport state. Qualification uses this after device recovery so its
    /// readiness samples and coordinator intervals cover the same boundary.
    #[cfg(test)]
    pub(crate) fn begin_realtime_timing_window(&mut self) -> anyhow::Result<()> {
        let driver = self
            .driver
            .as_mut()
            .context("Headless realtime playback residency is not active")?;
        driver.timing.begin_observation_window();
        Ok(())
    }

    /// Execute one video-only interval through the paired coordinator.
    pub(crate) fn run_video_interval<O: HeadlessGpuExecutionObserver>(
        &mut self,
        state: &mut AppState,
        observer: &mut O,
        gpu_completion_timeout: Duration,
    ) -> anyhow::Result<HeadlessRealtimeIntervalOutcome> {
        let driver = self
            .driver
            .as_mut()
            .context("Headless realtime playback residency is not active")?;
        run_headless_realtime_video_interval(
            &self.preview,
            state,
            &mut self.gpu,
            observer,
            gpu_completion_timeout,
            driver,
        )
    }

    /// Drain completions once at a declared realtime observation boundary.
    pub(crate) fn pump_preview_completion(
        &mut self,
        state: &mut AppState,
    ) -> anyhow::Result<PlaybackPreviewPumpOutcome> {
        anyhow::ensure!(
            self.driver.is_some(),
            "Headless realtime playback residency is not active"
        );
        Ok(pump_playback_preview(state, &self.preview))
    }

    /// Close the unresolved exact current-frame demand without advancing time.
    pub(crate) fn complete_current_video_opportunity<O: HeadlessGpuExecutionObserver>(
        &mut self,
        state: &mut AppState,
        observer: &mut O,
        timeout: Duration,
    ) -> anyhow::Result<HeadlessPreviewSample> {
        self.complete_current_opportunity(state, observer, timeout, false)
            .map(|result| result.0)
    }

    /// Prove the initial picture, then follow actual Audio startup to its resolved picture.
    pub(crate) fn complete_current_av_opportunity<O: HeadlessGpuExecutionObserver>(
        &mut self,
        state: &mut AppState,
        observer: &mut O,
        timeout: Duration,
    ) -> anyhow::Result<super::headless_av_evidence::HeadlessAvPictureCompletion> {
        anyhow::ensure!(
            state.is_playing(),
            "Headless AV recovery requires active play intent"
        );
        let original = HeadlessGpuCandidateIntent::from_state(state);
        let (sample, original_picture_proven, deadline) =
            self.complete_current_opportunity(state, observer, timeout, true)?;
        let completion = super::headless_av_evidence::HeadlessAvPictureCompletion::new(
            original,
            HeadlessGpuCandidateIntent::from_state(state),
            sample,
            original_picture_proven,
            state.playback_engine.snapshot(),
            state.audio_playback_snapshot(),
        )?;
        anyhow::ensure!(
            Instant::now() < deadline,
            "Audio completion evidence exceeded original recovery deadline"
        );
        Ok(completion)
    }

    fn complete_current_opportunity<O: HeadlessGpuExecutionObserver>(
        &mut self,
        state: &mut AppState,
        observer: &mut O,
        timeout: Duration,
        require_audio: bool,
    ) -> anyhow::Result<(HeadlessPreviewSample, bool, Instant)> {
        let driver = self
            .driver
            .as_mut()
            .context("Headless realtime playback residency is not active")?;
        let interval_deadline = Instant::now()
            .checked_add(timeout)
            .context("derive Headless terminal-observation deadline")?;
        let deadline = driver.absolute_deadline.map_or(interval_deadline, |absolute| {
            absolute.min(interval_deadline)
        });
        let completion_deadline = HeadlessGpuCompletionDeadline::at(deadline);
        let work_watch = self.preview.work_watch();
        let _pcm_wake = match (require_audio, &state.audio_playback) {
            (true, super::playback::AppAudioPlayback::Available(playback)) => {
                Some(playback.subscribe_pcm_completions(work_watch.progress_signal()))
            }
            _ => None,
        };
        let mut target_intent = HeadlessGpuCandidateIntent::from_state(state);
        let original_intent = target_intent;
        let mut original_picture_proven = false;
        let mut audio_stability_marker = None;
        let mut recovery_timing =
            HeadlessRealtimeIntervalTiming::for_engine(&state.playback_engine)?;
        loop {
            anyhow::ensure!(
                Instant::now() < deadline,
                "Headless exact recovery deadline elapsed before work: {}",
                headless_recovery_diagnostics(
                    driver,
                    &self.preview,
                    &self.gpu,
                    state,
                    target_intent,
                    deadline
                )
            );
            let drain_target_revision = work_watch.revision();
            let before_audio = HeadlessGpuCandidateIntent::from_state(state);
            let pcm_ready_before =
                require_audio && state.audio_playback_snapshot().activation_preroll_satisfied;
            original_picture_proven |= before_audio.epoch == original_intent.epoch
                && before_audio.frame == original_intent.frame
                && before_audio.quality_revision == original_intent.quality_revision
                && driver.sample(before_audio, &self.preview).current_gpu_ready
                && matches!(driver.candidate_output_binding.as_ref(),
                    Some(HeadlessGpuCandidateOutputBinding::Gpu(key))
                        if self.gpu.has_current_physical_output_for_key(key))
                && self.gpu.device_generation_terminal().is_none();
            if headless_av_requires_successor_gate(require_audio, original_picture_proven) {
                let successor_ready = prepare_headless_realtime_successor(
                    &self.preview,
                    state,
                    &mut self.gpu,
                    observer,
                    completion_deadline,
                    driver,
                    &mut recovery_timing,
                    pcm_ready_before,
                )?;
                #[cfg(test)]
                observer.av_activation_readiness(pcm_ready_before, successor_ready);
                match headless_av_audio_pump_mode(state.playback_clock_master(), successor_ready) {
                    HeadlessAvAudioPumpMode::PrerollWithoutClockCommit => {
                        // Priming owns an inactive physical output. Keep its
                        // PCM horizon filling while video cold preparation is
                        // incomplete, but withhold every Audio Device clock
                        // observation until that video gate is satisfied.
                        pump_headless_realtime_audio_before_picture(
                            state,
                            true,
                            &mut recovery_timing,
                        )?;
                    }
                    HeadlessAvAudioPumpMode::ObserveClock => {
                        pump_headless_realtime_audio(state, true, &mut recovery_timing)?;
                    }
                }
            } else if require_audio && state.is_playback_priming() {
                // Priming forbids device consumption. Fill the fresh PCM
                // generation while the initial picture is still in flight,
                // with the same clock restriction as the successor gate.
                pump_headless_realtime_audio_before_picture(state, true, &mut recovery_timing)?;
            }
            if require_audio {
                #[cfg(test)]
                observer.av_activation_readiness(
                    state.audio_playback_snapshot().activation_preroll_satisfied,
                    false,
                );
                let current = HeadlessGpuCandidateIntent::from_state(state);
                if current.frame != target_intent.frame {
                    anyhow::ensure!(
                        super::headless_av_evidence::can_retarget_after_initial_picture(
                            original_picture_proven,
                            original_intent,
                            target_intent,
                            current,
                            state.playback_engine.snapshot(),
                        ),
                        "Audio startup advanced without an exact initial picture and coherent transport: original_proven={original_picture_proven}, previous={target_intent:?}, next={current:?}, playback={:?}",
                        state.playback_engine.snapshot()
                    );
                    // The first physical Audio observation can resolve beyond
                    // the synthetic startup picture because callback buffers
                    // were filled while video primed. Playback deliberately
                    // preserves the original presentation deadline across the
                    // clock handoff for steady-state continuity. Inside this
                    // bounded recovery that inherited deadline may already be
                    // exhausted, so issue one exact demand for the Audio-owned
                    // coordinate against the existing recovery deadline.
                    target_intent = reissue_headless_av_audio_retarget(state, current, deadline)?;
                    audio_stability_marker = None;
                    driver.reset_candidate_reconciliation();
                }
                anyhow::ensure!(
                    current.epoch == target_intent.epoch && current.frame == target_intent.frame,
                    "Audio handoff changed the exact recovery epoch/frame: target={target_intent:?}, current={current:?}, transport={:?}, audio={:?}",
                    state.playback_engine.snapshot(),
                    state.audio_playback_snapshot()
                );
                let observed_at = Instant::now();
                anyhow::ensure!(
                    observed_at < deadline,
                    "Audio handoff exceeded original recovery deadline: {}",
                    headless_recovery_diagnostics(
                        driver,
                        &self.preview,
                        &self.gpu,
                        state,
                        target_intent,
                        deadline,
                    )
                );
                let sample = driver.sample(current, &self.preview);
                let physical_binding_matches = matches!(
                    driver.candidate_output_binding.as_ref(),
                    Some(HeadlessGpuCandidateOutputBinding::Gpu(key))
                        if self.gpu.has_current_physical_output_for_key(key)
                ) && self.gpu.device_generation_terminal().is_none();
                // The prior turn already completed current/successor priming.
                // Once the actual audio clock joins that exact physical output,
                // return before speculative uploads spend its presentation interval.
                if physical_binding_matches
                    && headless_av_recovery_ready(
                        sample,
                        state.playback_clock_master(),
                        Instant::now(),
                        deadline,
                    )
                {
                    // A bounded exact-picture recovery may legitimately leave
                    // Playback in Recovering until later clock coordinates
                    // provide the configured healthy-delivery window. The
                    // current physical picture and advancing Audio Device
                    // observation are sufficient to close this opportunity.
                    let playback = state.playback_engine.snapshot();
                    let observation = playback.audio_clock_observation.context(
                        "missing Audio observation while stabilizing picture completion",
                    )?;
                    let current_marker =
                        (observation.stream_generation, observation.consumed_frames);
                    if audio_stability_marker.is_some_and(|baseline| {
                        headless_audio_observation_advanced(baseline, current_marker)
                    }) {
                        return Ok((sample, original_picture_proven, deadline));
                    }
                    audio_stability_marker = Some(current_marker);
                    continue;
                }
            }
            let pump_outcome = pump_playback_preview(state, &self.preview);
            let accepted_terminal =
                accepted_headless_terminal_status(target_intent, pump_outcome.accepted_delivery);
            let current_intent = HeadlessGpuCandidateIntent::from_state(state);
            anyhow::ensure!(
                current_intent.epoch == target_intent.epoch
                    && current_intent.frame == target_intent.frame,
                "Headless recovery changed the exact epoch/frame before Ready proof"
            );
            if (require_audio || target_intent.pending_demand.is_some())
                && (self.gpu.has_submission_in_flight()
                    || should_attempt_headless_gpu_candidate(
                        driver.candidate_status,
                        driver.candidate_binding,
                        current_intent,
                        pump_outcome,
                    ))
            {
                let attempt = execute_headless_gpu_candidate(
                    &self.preview,
                    state,
                    &mut self.gpu,
                    observer,
                    completion_deadline,
                )
                .with_context(|| {
                    headless_recovery_diagnostics(
                        driver,
                        &self.preview,
                        &self.gpu,
                        state,
                        target_intent,
                        deadline,
                    )
                })?;
                driver.candidate_status = attempt.status;
                apply_headless_candidate_binding(
                    &mut driver.candidate_binding,
                    current_intent,
                    attempt.binding,
                );
                apply_headless_candidate_output_binding(
                    &mut driver.candidate_output_binding,
                    attempt.output_binding,
                );
            }
            if let Some(status) = accepted_terminal {
                driver.candidate_status = status;
            }
            let mut activation_made_progress = false;
            if require_audio
                && state.playback_clock_master()
                    != Some(mondrian_playback::ClockMaster::AudioDevice)
            {
                let audio_preroll_ready =
                    state.audio_playback_snapshot().activation_preroll_satisfied;
                let successor_ready = prepare_headless_realtime_successor(
                    &self.preview,
                    state,
                    &mut self.gpu,
                    observer,
                    completion_deadline,
                    driver,
                    &mut recovery_timing,
                    audio_preroll_ready,
                )?;
                // Publishing the audio-ready video gate made activation actionable
                // on this thread. No Preview worker will wake us for that change.
                activation_made_progress = original_picture_proven
                    && !pcm_ready_before
                    && audio_preroll_ready
                    && successor_ready;
            }
            let sampled_intent = HeadlessGpuCandidateIntent::from_state(state);
            let sample = driver.sample(sampled_intent, &self.preview);
            anyhow::ensure!(
                sampled_intent.epoch == target_intent.epoch
                    && sampled_intent.frame == target_intent.frame,
                "Headless recovery changed the exact epoch/frame during Ready proof"
            );
            anyhow::ensure!(
                Instant::now() < deadline,
                "Headless exact recovery completed after original deadline: {}",
                headless_recovery_diagnostics(
                    driver,
                    &self.preview,
                    &self.gpu,
                    state,
                    target_intent,
                    deadline
                )
            );
            let physical_binding_matches = matches!(
                driver.candidate_output_binding.as_ref(),
                Some(HeadlessGpuCandidateOutputBinding::Gpu(key))
                    if self.gpu.has_current_physical_output_for_key(key)
            ) && self.gpu.device_generation_terminal().is_none();
            original_picture_proven |= physical_binding_matches
                && sample.current_gpu_ready
                && sampled_intent.epoch == original_intent.epoch
                && sampled_intent.frame == original_intent.frame
                && sampled_intent.quality_revision == original_intent.quality_revision;
            if sample.current_gpu_ready
                && (!require_audio
                    || (physical_binding_matches
                        && headless_av_recovery_ready(
                            sample,
                            state.playback_clock_master(),
                            Instant::now(),
                            deadline,
                        )))
            {
                if require_audio {
                    // Physical Audio kept running during GPU execution. Refresh
                    // its clock before accepting this picture at the next loop's
                    // early completion seam; never freeze an old observation.
                    continue;
                }
                return Ok((sample, original_picture_proven, deadline));
            }
            if headless_terminal_observation_may_retarget_quality(target_intent, sampled_intent) {
                target_intent = sampled_intent;
                audio_stability_marker = None;
                driver.reset_candidate_reconciliation();
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "timed out retargeting Headless terminal observation to the latest quality demand: {target_intent:?}"
                );
                continue;
            }
            anyhow::ensure!(
                sampled_intent.epoch == target_intent.epoch
                    && sampled_intent.quality_revision == target_intent.quality_revision
                    && sampled_intent.frame == target_intent.frame,
                "Headless terminal observation changed intent before resolving its exact demand: target={target_intent:?}, current={sampled_intent:?}"
            );
            if state.playback_engine.snapshot().state == mondrian_playback::TransportState::Ended {
                anyhow::ensure!(
                    state.playback_engine.active_playback_demand().is_none(),
                    "ended transport must retire its timed playback demand: {:?}",
                    state.playback_engine.frame_demand()
                );
            }
            if !sample.current_gpu_ready
                && let Some(resolved_sample) = resolved_headless_recovery_terminal_sample(
                    require_audio,
                    target_intent,
                    sampled_intent,
                    self.preview.has_retained_gpu_output(),
                    driver.candidate_status,
                )
            {
                return Ok((resolved_sample, original_picture_proven, deadline));
            }
            // Consuming a demand can precede callback reconciliation. It is
            // neither a Ready proof nor a failure proof. AV recovery keeps
            // polling the exact intent, but never retries an explicit terminal
            // rejection as though it could still satisfy the same demand.
            anyhow::ensure!(
                !require_audio
                    || !matches!(
                        driver.candidate_status,
                        HeadlessGpuCandidateStatus::DroppedLate
                            | HeadlessGpuCandidateStatus::Unavailable
                    ),
                "Headless AV recovery current candidate was terminally rejected: {}",
                headless_recovery_diagnostics(
                    driver,
                    &self.preview,
                    &self.gpu,
                    state,
                    target_intent,
                    deadline
                )
            );
            anyhow::ensure!(
                Instant::now() < deadline,
                "timed out closing a real Headless terminal presentation: {}",
                headless_recovery_diagnostics(
                    driver,
                    &self.preview,
                    &self.gpu,
                    state,
                    target_intent,
                    deadline
                )
            );
            wait_for_headless_preview_revision(
                &work_watch,
                drain_target_revision,
                if require_audio {
                    deadline.min(Instant::now() + HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT)
                } else {
                    deadline
                },
                activation_made_progress
                    || (pump_outcome.needs_follow_up_poll
                        && !driver.candidate_status.requires_bounded_wait()),
            );
        }
    }

    /// Leave realtime coordinator scheduling at the declared observation boundary.
    pub(crate) fn finish_realtime(&mut self) -> anyhow::Result<HeadlessRealtimeCoordinatorTiming> {
        self.settled_picture = None;
        let driver = self
            .driver
            .take()
            .context("Headless realtime playback residency is not active")?;
        let picture = HeadlessSettledPictureEvidence::capture(&driver);
        let timing = driver.finish()?;
        self.settled_picture = picture;
        Ok(timing)
    }

    pub(crate) fn into_shutdown_owners(mut self) -> HeadlessRealtimeShutdownOwners {
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
        HeadlessRealtimeShutdownOwners { preview: self.preview, gpu: self.gpu }
    }
}

pub(crate) fn capture_headless_endurance_owner_snapshot(
    preview_owner: &HeadlessPreviewRuntime,
    gpu_owner: &HeadlessViewerGpuAdapter,
    state: &AppState,
) -> anyhow::Result<HeadlessEnduranceOwnerSnapshot> {
    project_headless_endurance_owner_snapshot(
        preview_owner.diagnostics(),
        gpu_owner.endurance_snapshot(),
        state.audio_endurance_snapshot(),
        state.pending_playback_frame_demand_identity().is_some(),
        state.background_endurance_snapshot().map_err(anyhow::Error::msg)?,
    )
}

fn project_headless_endurance_owner_snapshot(
    preview: super::preview_runtime::PreviewDiagnostics,
    gpu: HeadlessViewerGpuEnduranceSnapshot,
    audio: mondrian_media::AudioPlaybackSnapshot,
    playback_pending: bool,
    app_background: AppBackgroundEnduranceSnapshot,
) -> anyhow::Result<HeadlessEnduranceOwnerSnapshot> {
    let audio_buffer_owner =
        usize::from(audio.output.as_ref().is_some_and(|output| output.buffered_frames > 0));
    let pinned_viewer_owner = usize::from(preview.frame_store.pinned_viewer_bytes > 0);
    let owned_resource_units = [
        preview.work_callbacks.registrations_retained,
        preview.work_callbacks.retirements_active,
        preview.frame_store.media_aggregate_entries,
        preview.frame_store.media_aggregate_resource_units,
        preview.frame_store.viewer_entries,
        pinned_viewer_owner,
        preview.visual_program_cache.entries,
        gpu.submission_owners(),
        gpu.physical_output_owners(),
        gpu.staged_successor_owners(),
        audio.in_flight,
        audio_buffer_owner,
    ]
    .into_iter()
    .try_fold(0_usize, |total, value| total.checked_add(value))
    .ok_or_else(|| anyhow::anyhow!("Headless owned-resource inventory overflowed usize"))?;
    let preview_fatal_errors = [
        u64::from(preview.work_callbacks.has_failure()),
        u64::from(preview.visual_execution_health_failed),
        u64::from(preview.visual_dependency_health_failed),
        u64::from(preview.media_worker_health_failed),
        preview.worker_disconnected_drops,
        u64::from(preview.timeline_render_cache_start_failed),
    ]
    .into_iter()
    .try_fold(0_u64, |total, value| total.checked_add(value))
    .ok_or_else(|| anyhow::anyhow!("Preview failure count overflowed u64"))?;
    let audio_fatal_errors = [
        u64::from(matches!(
            audio.state,
            mondrian_media::AudioPlaybackState::ExecutionUnavailable
        )),
        audio.render_substitution_count,
        audio.render_generation_recovery_count,
        audio.underrun_recovery_count,
        audio.output_lifecycle.backend_loss_count,
        audio.output_lifecycle.deactivation_failed_count,
    ]
    .into_iter()
    .try_fold(0_u64, |total, value| total.checked_add(value))
    .ok_or_else(|| anyhow::anyhow!("Audio failure count overflowed u64"))?;
    let other_queue_depth = [
        preview.scheduler.pending_requests,
        preview.worker_queue.queued_jobs,
        preview.worker_queue.in_flight_jobs,
        audio.in_flight,
    ]
    .into_iter()
    .try_fold(0_usize, |total, value| total.checked_add(value))
    .ok_or_else(|| anyhow::anyhow!("Headless queue inventory overflowed usize"))?;
    let background = app_background.totals().map_err(anyhow::Error::msg)?;
    let other_queue_depth = usize_to_u64(other_queue_depth)?
        .checked_add(preview.work_callbacks.invocations_in_flight)
        .and_then(|value| value.checked_add(preview.work_callbacks.retirements_active as u64))
        .ok_or_else(|| anyhow::anyhow!("Preview callback work inventory overflowed u64"))?
        .checked_add(background.queue_depth)
        .ok_or_else(|| anyhow::anyhow!("Headless total queue inventory overflowed u64"))?;
    let owned_resource_units = usize_to_u64(owned_resource_units)?
        .checked_add(preview.work_callbacks.registrations_abandoned)
        .ok_or_else(|| anyhow::anyhow!("Preview callback resource inventory overflowed u64"))?
        .checked_add(background.owned_resource_units)
        .ok_or_else(|| anyhow::anyhow!("Headless total resource inventory overflowed u64"))?;
    let other_fatal_errors = preview_fatal_errors
        .checked_add(audio_fatal_errors)
        .ok_or_else(|| anyhow::anyhow!("Headless non-GPU failure count overflowed u64"))?;
    let app_background_fatal_errors = background
        .cumulative_failures
        .checked_add(background.worker_health_failures)
        .ok_or_else(|| anyhow::anyhow!("App background failure count overflowed u64"))?;
    let gpu_fatal_errors = gpu.fatal_error_count();
    let fatal_error_total = gpu_fatal_errors
        .checked_add(other_fatal_errors)
        .and_then(|value| value.checked_add(app_background_fatal_errors))
        .ok_or_else(|| anyhow::anyhow!("Headless total failure count overflowed u64"))?;
    Ok(HeadlessEnduranceOwnerSnapshot {
        playback_pending: u64::from(playback_pending),
        other_queue_depth,
        owned_resource_units,
        gpu_device_losses: gpu.device_loss_count(),
        gpu_fatal_errors,
        other_fatal_errors,
        app_background,
        fatal_error_total,
        owner_capture_failed: false,
    })
}

fn usize_to_u64(value: usize) -> anyhow::Result<u64> {
    u64::try_from(value).map_err(|_| anyhow::anyhow!("usize inventory exceeded u64"))
}

pub(crate) fn headless_terminal_observation_may_retarget_quality(
    target: HeadlessGpuCandidateIntent,
    current: HeadlessGpuCandidateIntent,
) -> bool {
    let Some(current_demand) = current.pending_demand else {
        return false;
    };
    target.epoch == current.epoch
        && target.frame == current.frame
        && current.quality_revision > target.quality_revision
        && current.pending_demand != target.pending_demand
        && current_demand.epoch == current.epoch
        && current_demand.quality_revision == current.quality_revision
        && current_demand.target_frame == current.frame
}

fn headless_recovery_diagnostics(
    driver: &HeadlessRealtimePlaybackDriver,
    preview: &HeadlessPreviewRuntime,
    gpu: &HeadlessViewerGpuAdapter,
    state: &AppState,
    target: HeadlessGpuCandidateIntent,
    deadline: Instant,
) -> String {
    let current = HeadlessGpuCandidateIntent::from_state(state);
    let sample = driver.sample(current, preview);
    let physical_output_matches = matches!(
        driver.candidate_output_binding.as_ref(),
        Some(HeadlessGpuCandidateOutputBinding::Gpu(key))
            if gpu.has_current_physical_output_for_key(key)
    );
    format!(
        "target={target:?}, current={current:?}, sample={sample:?}, candidate_status={:?}, candidate_binding={:?}, candidate_output_binding={:?}, exact_preview_output={:?}, physical_output_matches={physical_output_matches}, gpu_terminal={:?}, clock={:?}, transport={:?}, remaining={:?}, last_video_preroll={:?}, audio={:?}, preview={:?}, gpu={:?}",
        driver.candidate_status,
        driver.candidate_binding,
        driver.candidate_output_binding,
        preview.registered_exact_current_gpu_output_key(),
        gpu.device_generation_terminal(),
        state.playback_clock_master(),
        state.playback_engine.snapshot(),
        deadline.saturating_duration_since(Instant::now()),
        preview.last_video_preroll_observation_for_test(),
        state.audio_endurance_snapshot(),
        preview.diagnostics(),
        gpu.endurance_snapshot(),
    )
}

fn headless_recovery_may_finish_without_ready(
    require_audio: bool,
    target: HeadlessGpuCandidateIntent,
    current: HeadlessGpuCandidateIntent,
) -> bool {
    !require_audio && headless_demand_resolved_without_ready(target, current)
}

fn resolved_headless_recovery_terminal_sample(
    require_audio: bool,
    target: HeadlessGpuCandidateIntent,
    current: HeadlessGpuCandidateIntent,
    retained_output_available: bool,
    terminal_status: HeadlessGpuCandidateStatus,
) -> Option<HeadlessPreviewSample> {
    headless_recovery_may_finish_without_ready(require_audio, target, current).then_some(
        HeadlessPreviewSample {
            current_gpu_ready: false,
            stale_output_available: retained_output_available,
            unavailable: terminal_status == HeadlessGpuCandidateStatus::Unavailable,
        },
    )
}

fn headless_terminal_picture_recovery_required(
    require_audio: bool,
    terminal_status: HeadlessGpuCandidateStatus,
    terminal_quality_transition: bool,
    already_reissued: bool,
) -> bool {
    !already_reissued
        && (terminal_quality_transition
            || (!require_audio && terminal_status == HeadlessGpuCandidateStatus::DroppedLate))
}

fn resolved_headless_realtime_terminal_sample(
    target: HeadlessGpuCandidateIntent,
    current: HeadlessGpuCandidateIntent,
    retained_output_available: bool,
    terminal_status: HeadlessGpuCandidateStatus,
) -> Option<HeadlessPreviewSample> {
    (retained_output_available
        && matches!(
            terminal_status,
            HeadlessGpuCandidateStatus::DroppedLate | HeadlessGpuCandidateStatus::PresentedDegraded
        )
        && headless_demand_resolved_without_ready(target, current))
    .then_some(HeadlessPreviewSample {
        current_gpu_ready: false,
        stale_output_available: true,
        unavailable: false,
    })
}

fn dropped_picture_recovery_deadline(
    observed_at: Instant,
    safety_deadline: Instant,
    late_presentation_grace_ns: u64,
) -> Option<Instant> {
    let recovery_budget = Duration::from_nanos(late_presentation_grace_ns);
    let recovery_budget = if recovery_budget.is_zero() {
        HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT
    } else {
        recovery_budget
    };
    observed_at
        .checked_add(recovery_budget)
        .map(|deadline| deadline.min(safety_deadline))
        .filter(|deadline| *deadline > observed_at)
}

pub(crate) fn headless_demand_resolved_without_ready(
    target: HeadlessGpuCandidateIntent,
    current: HeadlessGpuCandidateIntent,
) -> bool {
    match target.pending_demand {
        Some(target_demand) => current.pending_demand != Some(target_demand),
        None => true,
    }
}

fn accepted_headless_terminal_status(
    target: HeadlessGpuCandidateIntent,
    accepted: Option<mondrian_playback::FrameDeliveryCandidate>,
) -> Option<HeadlessGpuCandidateStatus> {
    let accepted = accepted?;
    let identity = accepted.identity();
    if identity.epoch != target.epoch
        || identity.quality_revision != target.quality_revision
        || identity.target_frame != target.frame
    {
        return None;
    }
    match accepted.kind() {
        mondrian_playback::FrameDeliveryKind::Late => {
            Some(headless_terminal_delivery_status(accepted.kind()))
        }
        mondrian_playback::FrameDeliveryKind::StaleAvailable
        | mondrian_playback::FrameDeliveryKind::Blocked
        | mondrian_playback::FrameDeliveryKind::Canceled
        | mondrian_playback::FrameDeliveryKind::Failed => {
            Some(headless_terminal_delivery_status(accepted.kind()))
        }
        // Successful delivery is completed by a physical presentation ticket,
        // not the non-presentation candidate seam. Keep this defensive case
        // neutral so it cannot fabricate GPU readiness.
        mondrian_playback::FrameDeliveryKind::Ready
        | mondrian_playback::FrameDeliveryKind::Degraded => None,
    }
}

fn pump_headless_boundary_preview(
    state: &mut AppState,
    adapter: &impl PlaybackPreviewAdapter,
) -> (
    PlaybackPreviewPumpOutcome,
    Option<HeadlessGpuCandidateStatus>,
) {
    // Applying a terminal delivery may change quality and consume its demand.
    // Match the accepted receipt against the opportunity that entered the pump,
    // not the post-application snapshot selected by that same receipt.
    let current = HeadlessGpuCandidateIntent::from_state(state);
    let outcome = pump_playback_preview(state, adapter);
    let terminal = accepted_headless_terminal_status(current, outcome.accepted_delivery);
    (outcome, terminal)
}

/// Output publication alone is not a Ready outcome. Preserve the accepted
/// ticket's classification through both ordinary and callback-completed paths.
fn headless_published_candidate_status(
    otherwise_ready: HeadlessGpuCandidateStatus,
    completed: Option<super::playback::FramePresentationCompletion>,
) -> HeadlessGpuCandidateStatus {
    match completed.map(|receipt| receipt.delivery().kind()) {
        None | Some(mondrian_playback::FrameDeliveryKind::Ready) => otherwise_ready,
        Some(kind) => headless_terminal_delivery_status(kind),
    }
}

fn headless_terminal_delivery_status(
    kind: mondrian_playback::FrameDeliveryKind,
) -> HeadlessGpuCandidateStatus {
    match kind {
        mondrian_playback::FrameDeliveryKind::Late => HeadlessGpuCandidateStatus::DroppedLate,
        mondrian_playback::FrameDeliveryKind::Degraded => {
            HeadlessGpuCandidateStatus::PresentedDegraded
        }
        mondrian_playback::FrameDeliveryKind::StaleAvailable
        | mondrian_playback::FrameDeliveryKind::Blocked
        | mondrian_playback::FrameDeliveryKind::Canceled
        | mondrian_playback::FrameDeliveryKind::Failed
        | mondrian_playback::FrameDeliveryKind::Ready => HeadlessGpuCandidateStatus::Unavailable,
    }
}

fn run_headless_production_av_interval<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    gpu_completion_timeout: Duration,
    driver: &mut HeadlessRealtimePlaybackDriver,
) -> anyhow::Result<HeadlessPreviewSample> {
    match run_headless_realtime_interval(
        preview_service,
        state,
        gpu_adapter,
        observer,
        gpu_completion_timeout,
        driver,
        true,
    )? {
        HeadlessRealtimeIntervalOutcome::Advanced { sample, .. } => Ok(sample),
        HeadlessRealtimeIntervalOutcome::NaturalEnd { terminal_frame } => anyhow::bail!(
            "production A/V playback reached its authored natural end before the caller closed the observation window at frame {terminal_frame}"
        ),
    }
}

fn run_headless_realtime_video_interval<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    gpu_completion_timeout: Duration,
    driver: &mut HeadlessRealtimePlaybackDriver,
) -> anyhow::Result<HeadlessRealtimeIntervalOutcome> {
    run_headless_realtime_interval(
        preview_service,
        state,
        gpu_adapter,
        observer,
        gpu_completion_timeout,
        driver,
        false,
    )
}

fn run_headless_realtime_interval<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    gpu_completion_timeout: Duration,
    driver: &mut HeadlessRealtimePlaybackDriver,
    pump_audio: bool,
) -> anyhow::Result<HeadlessRealtimeIntervalOutcome> {
    let interval_started = Instant::now();
    let mut interval_timing = HeadlessRealtimeIntervalTiming::for_engine(&state.playback_engine)?;
    if let Some(finished_at) = driver.last_interval_finished_at {
        interval_timing.caller_gap.observe(
            interval_started.saturating_duration_since(finished_at),
            interval_timing.frame_period_ns,
        );
    }
    let work_watch = preview_service.work_watch();
    let interval_deadline = Instant::now()
        .checked_add(gpu_completion_timeout)
        .context("derive Headless GPU completion safety deadline")?;
    let safety_deadline_instant = driver.absolute_deadline.map_or(interval_deadline, |deadline| {
        deadline.min(interval_deadline)
    });
    let safety_deadline = HeadlessGpuCompletionDeadline::at(safety_deadline_instant);
    let sampled_epoch = state.playback_epoch();
    let sampled_frame = state.current_frame();
    let mut sampled_intent = HeadlessGpuCandidateIntent::from_state(state);
    let sampled_late_presentation_grace_ns = state
        .playback_engine
        .frame_demand()
        .filter(|demand| {
            demand.kind == mondrian_playback::FrameDemandKind::TimedPlayback
                && demand.epoch == sampled_intent.epoch
                && demand.identity().target_frame == sampled_intent.frame
                && demand.quality_revision <= sampled_intent.quality_revision
        })
        .map_or(0, |demand| demand.late_presentation_grace_ns);
    let mut dropped_picture_reissued = false;
    // A boundary presentation belongs to the newly current coordinate. Its
    // Ready delivery may atomically select a different Preview quality while
    // deliberately leaving that already-presented coordinate without another
    // demand. Consume the exact receipt once here instead of pretending the
    // old output satisfies the newer quality generation.
    let boundary_picture = driver.take_boundary_picture(sampled_epoch, sampled_frame);
    let mut presented_sample = match boundary_picture {
        Some(HeadlessBoundaryPictureOutcome::Presented(sample)) => Some(sample),
        Some(HeadlessBoundaryPictureOutcome::Terminal(status)) => {
            driver.candidate_status = status;
            anyhow::bail!(
                "Headless realtime boundary picture was terminally rejected: {}",
                headless_recovery_diagnostics(
                    driver,
                    preview_service,
                    gpu_adapter,
                    state,
                    sampled_intent,
                    safety_deadline_instant,
                )
            );
        }
        None => None,
    };
    let last_content_frame = state
        .last_content_frame()
        .context("resolve exact Headless realtime terminal frame")?;
    'interval: loop {
        retain_headless_interval_picture(
            &mut presented_sample,
            driver.sample(sampled_intent, preview_service),
        );
        let drain_target_revision = work_watch.revision();
        if presented_sample.is_none() {
            'preclock_picture: {
                // A settled owner snapshot can end while the next exact picture is
                // still Loading/InFlight. Re-entering realtime residency must close
                // that current-picture opportunity before the Audio clock is
                // allowed to advance; otherwise snapshot overhead is charged as a
                // fabricated dropped presentation interval.
                //
                // Once AudioDevice already owns the clock, its bounded render queue
                // must still be serviced while that picture resolves. Decoder and
                // GPU work are asynchronous, so pumping Audio here refreshes the
                // live device clock; a terminally late picture is then classified
                // stale while the transport follows that authority. Before handoff,
                // the same operation fills PCM without committing a device clock.
                // Omitting it converts an ordinary cold decode into a long physical
                // underrun and then makes that underrun hold the clock.
                pump_headless_realtime_audio_before_picture(
                    state,
                    pump_audio,
                    &mut interval_timing,
                )?;
                // Audio observations advance the authoritative Engine themselves.
                // If the unresolved picture's interval expired, reconcile that
                // actual boundary below; do not renew the picture or hold Audio.
                if state.playback_epoch() != sampled_epoch || state.current_frame() != sampled_frame
                {
                    // Capture the unresolved owner state before boundary
                    // reconciliation replaces its candidate and loading reason.
                    // This optional diagnostic observes an already expired
                    // picture; it does not renew its deadline or hold Audio.
                    tracing::debug!(
                        ?sampled_epoch,
                        sampled_frame,
                        advanced_epoch = ?state.playback_epoch(),
                        advanced_frame = state.current_frame(),
                        diagnostics = %headless_recovery_diagnostics(
                            driver,
                            preview_service,
                            gpu_adapter,
                            state,
                            sampled_intent,
                            safety_deadline_instant,
                        ),
                        "Headless audio boundary advanced before current picture proof"
                    );
                    break 'preclock_picture;
                }
                let pump_outcome = pump_playback_preview(state, preview_service);
                let accepted_terminal = accepted_headless_terminal_status(
                    sampled_intent,
                    pump_outcome.accepted_delivery,
                );
                let current_intent = HeadlessGpuCandidateIntent::from_state(state);
                if current_intent.epoch != sampled_intent.epoch
                    || current_intent.frame != sampled_intent.frame
                {
                    break 'preclock_picture;
                }
                if gpu_adapter.has_submission_in_flight()
                    || should_attempt_headless_gpu_candidate(
                        driver.candidate_status,
                        driver.candidate_binding,
                        current_intent,
                        pump_outcome,
                    )
                {
                    let candidate_started = Instant::now();
                    let attempt = execute_headless_gpu_candidate(
                        preview_service,
                        state,
                        gpu_adapter,
                        observer,
                        safety_deadline,
                    )?;
                    let completed_sample = completed_headless_candidate_sample(
                        &attempt,
                        sampled_intent,
                        preview_service.has_retained_gpu_output(),
                    );
                    interval_timing
                        .candidate
                        .observe(candidate_started.elapsed(), interval_timing.frame_period_ns);
                    driver.candidate_status = attempt.status;
                    apply_headless_candidate_binding(
                        &mut driver.candidate_binding,
                        current_intent,
                        attempt.binding,
                    );
                    apply_headless_candidate_output_binding(
                        &mut driver.candidate_output_binding,
                        attempt.output_binding,
                    );
                    retain_headless_interval_picture(
                        &mut presented_sample,
                        driver.sample(sampled_intent, preview_service),
                    );
                    if let Some(completed_sample) = completed_sample {
                        // Presentation may atomically select the next Preview
                        // quality. Retain the exact completed demand instead of
                        // re-reading that newer generation and erasing a physical
                        // picture that was already accepted for this interval.
                        retain_headless_interval_picture(&mut presented_sample, completed_sample);
                    }
                }
                if let Some(status) = accepted_terminal {
                    driver.candidate_status = status;
                    presented_sample = None;
                }
                if presented_sample.is_none() {
                    // A terminal delivery can rotate spatial quality before the
                    // next clock tick. This pre-clock wait then needs one current
                    // demand at that quality instead of waiting for a tick it owns.
                    // The Engine validates terminal ownership and the exact target.
                    let terminal_quality_transition =
                        state.playback_engine.frame_demand().is_some_and(|demand| {
                            demand.kind == mondrian_playback::FrameDemandKind::TimedPlayback
                                && current_intent.pending_demand.is_none()
                                && demand.epoch == current_intent.epoch
                                && demand.identity().target_frame == current_intent.frame
                                && demand.quality_revision < current_intent.quality_revision
                        });
                    if headless_terminal_picture_recovery_required(
                        pump_audio,
                        driver.candidate_status,
                        terminal_quality_transition,
                        dropped_picture_reissued,
                    ) {
                        let observed_at = Instant::now();
                        let recovery_deadline = dropped_picture_recovery_deadline(
                        observed_at,
                        safety_deadline_instant,
                        sampled_late_presentation_grace_ns,
                    )
                    .with_context(|| {
                        format!(
                            "Headless realtime dropped-picture recovery exceeded its safety deadline: {}",
                            headless_recovery_diagnostics(
                                driver,
                                preview_service,
                                gpu_adapter,
                                state,
                                sampled_intent,
                                safety_deadline_instant,
                            )
                        )
                    })?;
                        state
                            .reissue_current_frame_demand_for_recovery_until(recovery_deadline)
                            .context(
                                "reissue one bounded Headless dropped-picture recovery demand",
                            )?;
                        sampled_intent = HeadlessGpuCandidateIntent::from_state(state);
                        dropped_picture_reissued = true;
                        driver.reset_candidate_reconciliation();
                        continue 'interval;
                    }
                    let resolved_intent = HeadlessGpuCandidateIntent::from_state(state);
                    anyhow::ensure!(
                    resolved_intent.epoch == sampled_intent.epoch
                        && resolved_intent.frame == sampled_intent.frame,
                    "Headless realtime terminal delivery changed the pre-clock picture coordinate"
                );
                    if let Some(resolved_sample) = resolved_headless_realtime_terminal_sample(
                        sampled_intent,
                        resolved_intent,
                        preview_service.has_retained_gpu_output(),
                        driver.candidate_status,
                    ) {
                        // The exact video demand is terminal. Preserve the prior
                        // physical picture and count a stale interval; it is not a
                        // Ready presentation. Audio-master playback advances from
                        // the live device observation instead of renewing a frame
                        // whose presentation phase has already expired.
                        presented_sample = Some(resolved_sample);
                    } else {
                        anyhow::ensure!(
                            !matches!(
                                driver.candidate_status,
                                HeadlessGpuCandidateStatus::DroppedLate
                                    | HeadlessGpuCandidateStatus::Unavailable
                            ),
                            "Headless realtime pre-clock picture was terminally rejected: {}",
                            headless_recovery_diagnostics(
                                driver,
                                preview_service,
                                gpu_adapter,
                                state,
                                sampled_intent,
                                safety_deadline_instant,
                            )
                        );
                        let wait_observed_at = Instant::now();
                        anyhow::ensure!(
                            wait_observed_at < safety_deadline_instant,
                            "Headless realtime pre-clock picture exceeded its safety deadline: {}",
                            headless_recovery_diagnostics(
                                driver,
                                preview_service,
                                gpu_adapter,
                                state,
                                sampled_intent,
                                safety_deadline_instant,
                            )
                        );
                        let wait_started = Instant::now();
                        wait_for_headless_preview_revision(
                            &work_watch,
                            drain_target_revision,
                            safety_deadline_instant,
                            pump_outcome.needs_follow_up_poll
                                && !driver.candidate_status.requires_bounded_wait(),
                        );
                        interval_timing
                            .wait
                            .observe(wait_started.elapsed(), interval_timing.frame_period_ns);
                        continue 'interval;
                    }
                }
            }
        }
        // Maintain the same bounded successor/lookahead owner before the
        // AudioDevice observation can advance this exact interval. A stable
        // device clock commonly advances on the first poll, so replenishing
        // only after a non-advancing poll eventually drains the startup
        // horizon and makes a later current demand terminally Late. The
        // helper admits at most one missing speculative evaluation per turn.
        if state.playback_epoch() == sampled_epoch && state.current_frame() == sampled_frame {
            let _ = prepare_headless_realtime_successor(
                preview_service,
                state,
                gpu_adapter,
                observer,
                safety_deadline,
                driver,
                &mut interval_timing,
                true,
            )?;
            pump_headless_realtime_audio(state, pump_audio, &mut interval_timing)?;
        }
        let now = Instant::now();
        if state.playback_epoch() == sampled_epoch && state.current_frame() == sampled_frame {
            let clock_started = Instant::now();
            let _advance = state.advance_playback_clock_at(now);
            interval_timing
                .clock_advance
                .observe(clock_started.elapsed(), interval_timing.frame_period_ns);
            #[cfg(test)]
            if _advance.status == super::playback::PlaybackAdvanceStatus::ReachedEnd {
                observer.video_clock_ended(now, Instant::now(), preview_service);
            }
        }
        let coordinate_changed =
            state.playback_epoch() != sampled_epoch || state.current_frame() != sampled_frame;
        let sample_candidate_status = driver.candidate_status;
        // The promotion and retries below serve the next coordinate. Include
        // their cost in this turn, but never credit them to a stale sample.
        let attempted_before_boundary = interval_timing.candidate.observations > 0;
        // The exact successor was rendered and retained before AudioDevice
        // advanced this coordinate. Give that already-usable physical output
        // the first boundary operation; draining unrelated Preview deliveries
        // can otherwise consume the new frame's entire presentation budget.
        let prepared_boundary_promoted = if coordinate_changed {
            promote_exact_headless_boundary_successor(
                preview_service,
                state,
                gpu_adapter,
                observer,
                safety_deadline,
                now,
                driver,
                &mut interval_timing,
            )?
        } else {
            false
        };
        #[cfg(target_os = "macos")]
        let cpu_before =
            headless_playback_cpu_diagnostics_enabled().then(headless_playback_cpu_observation);
        let preview_pump_started = Instant::now();
        let (pump_outcome, accepted_terminal) =
            pump_headless_boundary_preview(state, preview_service);
        let preview_pump_elapsed = preview_pump_started.elapsed();
        interval_timing
            .preview_pump
            .observe(preview_pump_elapsed, interval_timing.frame_period_ns);
        #[cfg(target_os = "macos")]
        if let Some((before, probe_setup_us)) = cpu_before {
            let (after, probe_finish_us) = headless_playback_cpu_observation();
            let cpu_ns = before.as_ref().ok().zip(after.as_ref().ok()).and_then(|(b, a)| {
                (b.thread_id == a.thread_id)
                    .then(|| a.cpu_time_ns.checked_sub(b.cpu_time_ns))
                    .flatten()
            });
            if let Some(cpu_ns) = cpu_ns {
                let timing = &mut interval_timing.preview_pump;
                timing.cpu_probe_observations = timing.cpu_probe_observations.saturating_add(1);
                timing.retain_cpu_sample(HeadlessStageCpuSample {
                    wall_us: preview_pump_elapsed.as_micros().min(u128::from(u64::MAX)) as u64,
                    thread_cpu_us: cpu_ns / 1_000,
                    probe_setup_us,
                    probe_finish_us,
                });
            } else {
                interval_timing.preview_pump.cpu_probe_errors =
                    interval_timing.preview_pump.cpu_probe_errors.saturating_add(1);
            }
            if preview_pump_elapsed > Duration::from_millis(5) {
                tracing::warn!(
                    wall_us = preview_pump_elapsed.as_micros(),
                    thread_cpu_us = cpu_ns.map(|ns| ns / 1_000),
                    probe_setup_us,
                    probe_finish_us,
                    ?before,
                    ?after,
                    "slow Preview pump CPU/wall diagnostic"
                );
            }
        }
        if coordinate_changed {
            let sample = completed_headless_interval_sample(
                presented_sample,
                driver.sample(sampled_intent, preview_service),
            );
            let current_intent = HeadlessGpuCandidateIntent::from_state(state);
            if !prepared_boundary_promoted {
                let already_visible_at = preview_service
                    .registered_gpu_output_key()
                    .filter(|key| gpu_adapter.has_current_physical_output_for_key(key))
                    .map(|_| now);
                let candidate_started = Instant::now();
                let attempt = execute_headless_gpu_candidate_at(
                    preview_service,
                    state,
                    gpu_adapter,
                    observer,
                    safety_deadline,
                    already_visible_at,
                )?;
                interval_timing
                    .candidate
                    .observe(candidate_started.elapsed(), interval_timing.frame_period_ns);
                driver.candidate_status = attempt.status;
                driver.retain_boundary_attempt(
                    current_intent,
                    &attempt,
                    preview_service.has_retained_gpu_output(),
                );
                apply_headless_candidate_binding(
                    &mut driver.candidate_binding,
                    current_intent,
                    attempt.binding,
                );
                apply_headless_candidate_output_binding(
                    &mut driver.candidate_output_binding,
                    attempt.output_binding,
                );
            }
            if let Some(status) = accepted_terminal {
                driver.candidate_status = status;
                driver.retain_boundary_terminal(
                    current_intent,
                    status,
                    preview_service.has_retained_gpu_output(),
                );
            }
            // Start servicing the new coordinate's future horizon at the
            // boundary that created it. Waiting until the next interval can
            // lose a complete frame of decode time when its first AudioDevice
            // observation immediately advances again. The pre-clock call
            // above remains the bounded retry/completion opportunity.
            let _ = prepare_headless_realtime_successor(
                preview_service,
                state,
                gpu_adapter,
                observer,
                safety_deadline,
                driver,
                &mut interval_timing,
                true,
            )?;
            interval_timing
                .total
                .observe(interval_started.elapsed(), interval_timing.frame_period_ns);
            let advanced_frames = if state.playback_epoch() == sampled_epoch {
                state.current_frame().saturating_sub(sampled_frame).max(1) as u64
            } else {
                1
            };
            driver.timing.record_interval(
                sample,
                sample_candidate_status,
                attempted_before_boundary,
                advanced_frames,
                interval_timing,
            );
            driver.last_interval_finished_at = Some(Instant::now());
            return Ok(HeadlessRealtimeIntervalOutcome::Advanced {
                epoch: sampled_epoch,
                frame: sampled_frame,
                sample,
            });
        }
        let transport = state.playback_engine.snapshot();
        if transport.epoch == sampled_epoch
            && transport.state == mondrian_playback::TransportState::Ended
            && transport.position.frame == sampled_frame
            && transport.position.frame == last_content_frame
        {
            return Ok(HeadlessRealtimeIntervalOutcome::NaturalEnd {
                terminal_frame: transport.position.frame,
            });
        }
        anyhow::ensure!(
            state.is_playing(),
            "Headless realtime playback stopped before the sampled frame advanced: sampled_epoch={sampled_epoch:?}, sampled_frame={sampled_frame}, current_epoch={:?}, current_frame={}, transport={:?}, last_content_frame={:?}",
            transport.epoch,
            transport.position.frame,
            transport.state,
            state.last_content_frame().ok(),
        );

        let current_intent = HeadlessGpuCandidateIntent::from_state(state);
        if gpu_adapter.has_submission_in_flight()
            || should_attempt_headless_gpu_candidate(
                driver.candidate_status,
                driver.candidate_binding,
                current_intent,
                pump_outcome,
            )
        {
            let candidate_started = Instant::now();
            let attempt = execute_headless_gpu_candidate(
                preview_service,
                state,
                gpu_adapter,
                observer,
                safety_deadline,
            )?;
            interval_timing
                .candidate
                .observe(candidate_started.elapsed(), interval_timing.frame_period_ns);
            driver.candidate_status = attempt.status;
            apply_headless_candidate_binding(
                &mut driver.candidate_binding,
                current_intent,
                attempt.binding,
            );
            apply_headless_candidate_output_binding(
                &mut driver.candidate_output_binding,
                attempt.output_binding,
            );
            retain_headless_interval_picture(
                &mut presented_sample,
                driver.sample(sampled_intent, preview_service),
            );
        }
        let wait_observed_at = Instant::now();
        let phase_wake = state.playback_next_wake_deadline();
        let presentation_deadline = state.playback_frame_deadline_at(wait_observed_at);
        let wake_deadline = [phase_wake, presentation_deadline]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(safety_deadline_instant)
            .min(safety_deadline_instant);
        anyhow::ensure!(
            wait_observed_at < safety_deadline_instant,
            "Headless realtime playback interval exceeded its safety deadline"
        );
        let wait_started = Instant::now();
        wait_for_headless_preview_revision(
            &work_watch,
            drain_target_revision,
            wake_deadline,
            pump_outcome.needs_follow_up_poll && !driver.candidate_status.requires_bounded_wait(),
        );
        interval_timing
            .wait
            .observe(wait_started.elapsed(), interval_timing.frame_period_ns);
    }
}

fn headless_av_recovery_ready(
    sample: HeadlessPreviewSample,
    clock: Option<mondrian_playback::ClockMaster>,
    observed_at: Instant,
    deadline: Instant,
) -> bool {
    sample.current_gpu_ready
        && !sample.unavailable
        && clock == Some(mondrian_playback::ClockMaster::AudioDevice)
        && observed_at < deadline
}

fn headless_audio_observation_advanced(baseline: (u64, u64), current: (u64, u64)) -> bool {
    current.0 == baseline.0 && current.1 > baseline.1
}

fn reissue_headless_av_audio_retarget(
    state: &mut AppState,
    current: HeadlessGpuCandidateIntent,
    recovery_deadline: Instant,
) -> anyhow::Result<HeadlessGpuCandidateIntent> {
    state
        .reissue_current_frame_demand_for_recovery_until(recovery_deadline)
        .context("reissue Audio-resolved Headless AV recovery picture")?;
    let reissued = HeadlessGpuCandidateIntent::from_state(state);
    anyhow::ensure!(
        reissued.epoch == current.epoch
            && reissued.frame == current.frame
            && reissued.quality_revision == current.quality_revision,
        "Audio recovery demand reissue changed its exact epoch/frame/quality: before={current:?}, after={reissued:?}"
    );
    Ok(reissued)
}

fn headless_av_successor_gate_satisfied(
    clock: Option<mondrian_playback::ClockMaster>,
    startup_horizon_ready: bool,
) -> bool {
    clock == Some(mondrian_playback::ClockMaster::AudioDevice) || startup_horizon_ready
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadlessAvAudioPumpMode {
    PrerollWithoutClockCommit,
    ObserveClock,
}

fn headless_av_audio_pump_mode(
    clock: Option<mondrian_playback::ClockMaster>,
    startup_horizon_ready: bool,
) -> HeadlessAvAudioPumpMode {
    if headless_av_successor_gate_satisfied(clock, startup_horizon_ready) {
        HeadlessAvAudioPumpMode::ObserveClock
    } else {
        HeadlessAvAudioPumpMode::PrerollWithoutClockCommit
    }
}

fn headless_av_requires_successor_gate(require_audio: bool, current_picture_proven: bool) -> bool {
    require_audio && current_picture_proven
}

fn headless_av_startup_horizon_ready(
    immediate_successor_ready: bool,
    cold_activation_media_ready: bool,
) -> bool {
    immediate_successor_ready && cold_activation_media_ready
}

fn headless_may_stage_missing_distant_lookahead(
    clock: Option<mondrian_playback::ClockMaster>,
) -> bool {
    clock != Some(mondrian_playback::ClockMaster::AudioDevice)
}

fn completed_headless_interval_sample(
    presented_sample: Option<HeadlessPreviewSample>,
    boundary_sample: HeadlessPreviewSample,
) -> HeadlessPreviewSample {
    presented_sample.unwrap_or(boundary_sample)
}

fn retain_headless_interval_picture(
    presented_sample: &mut Option<HeadlessPreviewSample>,
    candidate: HeadlessPreviewSample,
) {
    if candidate.current_gpu_ready && !candidate.unavailable {
        *presented_sample = Some(candidate);
    }
}

#[allow(clippy::too_many_arguments)]
fn promote_exact_headless_boundary_successor<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    safety_deadline: HeadlessGpuCompletionDeadline,
    boundary_at: Instant,
    driver: &mut HeadlessRealtimePlaybackDriver,
    timing: &mut HeadlessRealtimeIntervalTiming,
) -> anyhow::Result<bool> {
    let current_playback_intent =
        state.preview_execution_snapshot(Instant::now()).transport().playback_intent();
    let Some(prepared_key) =
        preview_service.registered_relevant_prepared_gpu_output_key(current_playback_intent, None)
    else {
        return Ok(false);
    };
    if !gpu_adapter.has_prepared_physical_output_for_key(&prepared_key) {
        return Ok(false);
    }

    let current_intent = HeadlessGpuCandidateIntent::from_state(state);
    let candidate_started = Instant::now();
    let attempt = execute_headless_gpu_candidate_at(
        preview_service,
        state,
        gpu_adapter,
        observer,
        safety_deadline,
        Some(boundary_at),
    )?;
    timing.candidate.observe(candidate_started.elapsed(), timing.frame_period_ns);
    driver.candidate_status = attempt.status;
    driver.retain_boundary_attempt(
        current_intent,
        &attempt,
        preview_service.has_retained_gpu_output(),
    );
    apply_headless_candidate_binding(
        &mut driver.candidate_binding,
        current_intent,
        attempt.binding,
    );
    apply_headless_candidate_output_binding(
        &mut driver.candidate_output_binding,
        attempt.output_binding,
    );
    Ok(matches!(
        driver.candidate_status,
        HeadlessGpuCandidateStatus::Ready | HeadlessGpuCandidateStatus::QueuedReady
    ) && driver.sample(current_intent, preview_service).current_gpu_ready)
}

fn prepare_headless_realtime_successor<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    safety_deadline: HeadlessGpuCompletionDeadline,
    driver: &mut HeadlessRealtimePlaybackDriver,
    timing: &mut HeadlessRealtimeIntervalTiming,
    publish_preroll_readiness: bool,
) -> anyhow::Result<bool> {
    if headless_candidate_may_prepare_successor(driver.candidate_status, || {
        use mondrian_playback::TransportState;

        // Like Window Viewer preparation, check for a pending obligation.
        // Playback retains its active ticket even after accepting a terminal
        // delivery. The previous picture remains visible while we prepare.
        matches!(
            state.playback_engine.snapshot().state,
            TransportState::Playing | TransportState::Recovering
        ) && state.pending_playback_frame_demand_identity().is_none()
            && preview_service.has_retained_gpu_output()
    }) {
        // Callback-cleanup owners can fill the bounded submission lifecycle
        // even though their GPU work is already complete. Reconcile one through
        // the ordinary presentation path before deciding that the immediate
        // successor has no physical submission capacity. This preserves the
        // queue-ahead invariant instead of charging a full GPU render to the
        // next frame boundary.
        if gpu_adapter.submission_capacity_is_full() {
            let current_intent = HeadlessGpuCandidateIntent::from_state(state);
            let candidate_started = Instant::now();
            let attempt = execute_headless_gpu_candidate(
                preview_service,
                state,
                gpu_adapter,
                observer,
                safety_deadline,
            )?;
            timing.candidate.observe(candidate_started.elapsed(), timing.frame_period_ns);
            driver.candidate_status = attempt.status;
            driver.retain_boundary_attempt(
                current_intent,
                &attempt,
                preview_service.has_retained_gpu_output(),
            );
            apply_headless_candidate_binding(
                &mut driver.candidate_binding,
                current_intent,
                attempt.binding,
            );
            apply_headless_candidate_output_binding(
                &mut driver.candidate_output_binding,
                attempt.output_binding,
            );
        }
        let successor_intent = state
            .preview_successor_execution_request(Instant::now())
            .map(|request| request.snapshot().transport().playback_intent());
        let already_prepared = successor_intent.is_some_and(|intent| {
            driver.prepared_successor_intent == Some(intent)
                && (preview_service.has_prepared_successor_for_intent(intent)
                    || gpu_adapter.has_successor_submission_for_intent(intent))
        });
        let successor_prepared = if successor_intent.is_none() {
            true
        } else if !already_prepared {
            let started = Instant::now();
            let ready = if let Some(intent) = prepare_headless_preview_successor(
                preview_service,
                state,
                gpu_adapter,
                safety_deadline,
                false,
            )? {
                driver.prepared_successor_intent = Some(intent);
                true
            } else {
                false
            };
            observer.successor_preparation(ready);
            timing.successor.observe(started.elapsed(), timing.frame_period_ns);
            ready
        } else {
            true
        };
        // The exact immediate successor remains the first prerequisite. Before
        // AudioDevice starts, fill the bounded cold horizon because an initial
        // YUV upload can exceed one picture period. Once AudioDevice owns time,
        // retain that horizon but do not synchronously evaluate a missing far
        // future frame on the coordinator thread. Steady state replenishes the
        // exact immediate successor; far-lookahead evaluation has no authority
        // to delay an AudioDevice observation.
        let _cold_activation_gpu_prepared = if successor_prepared {
            let started = Instant::now();
            let prepared =
                if headless_may_stage_missing_distant_lookahead(state.playback_clock_master()) {
                    stage_headless_preview_lookahead(preview_service, state, gpu_adapter)?
                } else {
                    retain_headless_preview_lookahead(preview_service, state, gpu_adapter)?
                };
            timing.lookahead.observe(started.elapsed(), timing.frame_period_ns);
            prepared
        } else {
            false
        };
        // `stage_headless_preview_lookahead` can make the final missing media
        // and cold-activation inputs resident in this turn. Publish only after
        // that mutation so the Engine observes the completed horizon rather
        // than retaining the pre-stage snapshot until the recovery deadline.
        // The request is recaptured here and therefore remains bound to the
        // original active Priming demand even after its Ready delivery has
        // consumed terminal presentation authority.
        if successor_prepared && publish_preroll_readiness {
            observe_playback_video_preroll_with_successor(
                state,
                preview_service,
                mondrian_playback::VideoPrerollSuccessor::Ready,
            );
        }
        let cold_activation_media_ready = preview_service
            .video_preroll(state.preview_video_preroll_request(Instant::now()))
            .is_none_or(|readiness| readiness.bounded_cold_activation_ready);
        return Ok(headless_av_startup_horizon_ready(
            successor_prepared,
            cold_activation_media_ready,
        ));
    }
    Ok(false)
}

fn pump_headless_realtime_audio(
    state: &mut AppState,
    pump_audio: bool,
    timing: &mut HeadlessRealtimeIntervalTiming,
) -> anyhow::Result<()> {
    if !pump_audio {
        return Ok(());
    }
    let audio_started = Instant::now();
    state.pump_audio_output()?;
    timing.audio_pump.observe(audio_started.elapsed(), timing.frame_period_ns);
    Ok(())
}

fn pump_headless_realtime_audio_before_picture(
    state: &mut AppState,
    pump_audio: bool,
    timing: &mut HeadlessRealtimeIntervalTiming,
) -> anyhow::Result<()> {
    if !pump_audio {
        return Ok(());
    }
    let audio_started = Instant::now();
    match headless_av_audio_pump_mode(state.playback_clock_master(), false) {
        HeadlessAvAudioPumpMode::ObserveClock => state.pump_audio_output()?,
        HeadlessAvAudioPumpMode::PrerollWithoutClockCommit => {
            state.pump_audio_output_without_clock_commit()?;
        }
    }
    timing.audio_pump.observe(audio_started.elapsed(), timing.frame_period_ns);
    Ok(())
}

pub(crate) fn execute_headless_gpu_candidate<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    gpu_completion_deadline: HeadlessGpuCompletionDeadline,
) -> anyhow::Result<HeadlessGpuCandidateAttempt> {
    execute_headless_gpu_candidate_at(
        preview_service,
        state,
        gpu_adapter,
        observer,
        gpu_completion_deadline,
        None,
    )
}

pub(crate) fn execute_headless_gpu_candidate_at<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    gpu_completion_deadline: HeadlessGpuCompletionDeadline,
    already_visible_at: Option<Instant>,
) -> anyhow::Result<HeadlessGpuCandidateAttempt> {
    execute_headless_gpu_candidate_after_completion_drain(
        preview_service,
        state,
        gpu_adapter,
        observer,
        gpu_completion_deadline,
        already_visible_at,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_headless_gpu_candidate_after_completion_drain<O: HeadlessGpuExecutionObserver>(
    preview_service: &HeadlessPreviewRuntime,
    state: &mut AppState,
    gpu_adapter: &mut HeadlessViewerGpuAdapter,
    observer: &mut O,
    gpu_completion_deadline: HeadlessGpuCompletionDeadline,
    already_visible_at: Option<Instant>,
    may_continue_after_completion: bool,
) -> anyhow::Result<HeadlessGpuCandidateAttempt> {
    let attempted_intent = HeadlessGpuCandidateIntent::from_state(state);
    let submission_was_in_flight = gpu_adapter.has_submission_in_flight();
    #[cfg(test)]
    observer.gpu_candidate_started(preview_service);
    let candidate = if already_visible_at.is_some() {
        present_headless_preview_candidate_at(
            preview_service,
            state,
            gpu_adapter,
            gpu_completion_deadline,
            already_visible_at,
        )?
    } else {
        present_headless_preview_candidate(
            preview_service,
            state,
            gpu_adapter,
            gpu_completion_deadline,
        )?
    };
    // The adapter has finalized Presented/NoDemand before returning its output.
    // Queue-published outputs still keep their CPU reuse owner until the real
    // submission retires; registration alone cannot release that protection.
    if matches!(&candidate, HeadlessPreviewCandidate::Presented { .. })
        && !gpu_adapter.has_submission_in_flight()
        && gpu_adapter.device_generation_terminal().is_none()
        && let Some(key) = preview_service.registered_exact_current_gpu_output_key()
        && gpu_adapter.has_current_physical_output_for_key(&key)
    {
        let intent = state.preview_execution_snapshot(Instant::now()).transport().playback_intent();
        preview_service.release_completed_gpu_evaluation(&key, intent);
    }
    let settled_native_import_sources = if gpu_adapter.has_submission_in_flight() {
        None
    } else {
        Some(gpu_adapter.retire_released_native_import_sources(gpu_completion_deadline)?)
    };
    match candidate {
        HeadlessPreviewCandidate::Presented { output, completed_presentation } => {
            let completed_demand =
                completed_presentation.map(|receipt| receipt.delivery().identity());
            let ready_binding =
                ready_headless_candidate_binding(attempted_intent, completed_demand);
            let (status, binding, output_binding) = match output {
                HeadlessPresentedOutput::Gpu { execution } => {
                    let mut execution = *execution;
                    if let Some(retained_sources) = settled_native_import_sources {
                        execution.native_import_retained_sources = retained_sources;
                    }
                    let output_key = preview_service.registered_gpu_output_key().context(
                        "published Headless GPU execution omitted its Runtime output binding",
                    )?;
                    observer.execution_completed(
                        execution,
                        HeadlessGpuExecutionDisposition::PublishedCurrent,
                        completed_demand,
                    );
                    (
                        HeadlessGpuCandidateStatus::Ready,
                        ready_binding,
                        HeadlessGpuCandidateOutputBindingUpdate::Gpu(output_key),
                    )
                }
                HeadlessPresentedOutput::QueuedGpu => {
                    let output_key = preview_service.registered_gpu_output_key().context(
                        "queue-published Headless GPU output omitted its Runtime binding",
                    )?;
                    (
                        HeadlessGpuCandidateStatus::QueuedReady,
                        ready_binding,
                        HeadlessGpuCandidateOutputBindingUpdate::Gpu(output_key),
                    )
                }
                HeadlessPresentedOutput::CurrentGpu => {
                    let output_key = preview_service
                        .registered_gpu_output_key()
                        .context("current Headless GPU output omitted its Runtime binding")?;
                    observer.current_output_presented(completed_demand);
                    if gpu_adapter.has_submission_in_flight() {
                        (
                            HeadlessGpuCandidateStatus::QueuedReady,
                            ready_binding,
                            HeadlessGpuCandidateOutputBindingUpdate::Gpu(output_key),
                        )
                    } else {
                        (
                            HeadlessGpuCandidateStatus::Ready,
                            ready_binding,
                            HeadlessGpuCandidateOutputBindingUpdate::Gpu(output_key),
                        )
                    }
                }
                HeadlessPresentedOutput::Transparent | HeadlessPresentedOutput::Raster(_) => (
                    HeadlessGpuCandidateStatus::Ready,
                    ready_binding,
                    HeadlessGpuCandidateOutputBindingUpdate::NonGpu,
                ),
            };
            let status = headless_published_candidate_status(status, completed_presentation);
            // A queued publication can return its receipt again at retirement.
            // Only the attempt that consumed the pending ticket presented it.
            #[cfg(test)]
            if let Some(demand) = completed_demand
                && attempted_intent.pending_demand == Some(demand)
                && matches!(
                    output_binding,
                    HeadlessGpuCandidateOutputBindingUpdate::Gpu(_)
                )
            {
                observer.gpu_demand_presented(demand);
            }
            Ok(HeadlessGpuCandidateAttempt { status, binding, output_binding, completed_demand })
        }
        HeadlessPreviewCandidate::CompletedGpu { execution, disposition } => {
            let mut execution = *execution;
            if let Some(retained_sources) = settled_native_import_sources {
                execution.native_import_retained_sources = retained_sources;
            }
            let terminal_status = match disposition {
                HeadlessCompletedGpuDisposition::TerminalDelivery(kind) => {
                    Some(headless_terminal_delivery_status(kind))
                }
                HeadlessCompletedGpuDisposition::PublishedCurrent { completed_presentation } => {
                    let status = headless_published_candidate_status(
                        HeadlessGpuCandidateStatus::Ready,
                        completed_presentation,
                    );
                    (!matches!(status, HeadlessGpuCandidateStatus::Ready)).then_some(status)
                }
                HeadlessCompletedGpuDisposition::PreparedSuccessor
                | HeadlessCompletedGpuDisposition::Released => None,
            };
            let (publication, completed_demand) = match disposition {
                HeadlessCompletedGpuDisposition::PublishedCurrent { completed_presentation } => (
                    HeadlessGpuExecutionDisposition::PublishedCurrent,
                    completed_presentation.map(|receipt| receipt.delivery().identity()),
                ),
                HeadlessCompletedGpuDisposition::PreparedSuccessor => {
                    (HeadlessGpuExecutionDisposition::PreparedSuccessor, None)
                }
                HeadlessCompletedGpuDisposition::Released => {
                    (HeadlessGpuExecutionDisposition::Released, None)
                }
                HeadlessCompletedGpuDisposition::TerminalDelivery(kind) => (
                    HeadlessGpuExecutionDisposition::TerminalRejected(kind),
                    None,
                ),
            };
            observer.execution_completed(execution, publication, completed_demand);
            if let Some(status) = terminal_status {
                // Carry the accepted terminal publication result across this
                // candidate-call boundary. Draining another candidate here can
                // observe the late artifact as exact Current after its Frame
                // Demand was consumed and incorrectly overwrite the terminal
                // result with Ready.
                return Ok(HeadlessGpuCandidateAttempt {
                    status,
                    binding: HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
                    output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
                    completed_demand: None,
                });
            }
            if may_continue_after_completion {
                let mut continued = execute_headless_gpu_candidate_after_completion_drain(
                    preview_service,
                    state,
                    gpu_adapter,
                    observer,
                    gpu_completion_deadline,
                    already_visible_at,
                    false,
                )?;
                if continued.completed_demand.is_none() {
                    continued.completed_demand = completed_demand;
                }
                if continued.binding == HeadlessGpuCandidateBindingUpdate::SatisfiedIntent {
                    continued.binding = ready_headless_candidate_binding(
                        attempted_intent,
                        continued.completed_demand,
                    );
                }
                return Ok(continued);
            }
            Ok(HeadlessGpuCandidateAttempt {
                status: HeadlessGpuCandidateStatus::Loading,
                binding: HeadlessGpuCandidateBindingUpdate::RetryCurrentIntent,
                output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
                completed_demand: None,
            })
        }
        HeadlessPreviewCandidate::Loading => {
            let submission_is_in_flight = gpu_adapter.has_submission_in_flight();
            Ok(HeadlessGpuCandidateAttempt {
                status: if submission_is_in_flight {
                    HeadlessGpuCandidateStatus::InFlight
                } else {
                    HeadlessGpuCandidateStatus::Loading
                },
                binding: if submission_is_in_flight && submission_was_in_flight {
                    HeadlessGpuCandidateBindingUpdate::Preserve
                } else {
                    HeadlessGpuCandidateBindingUpdate::AttemptedIntent
                },
                output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
                completed_demand: None,
            })
        }
        HeadlessPreviewCandidate::Backpressured => Ok(HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::Backpressured,
            binding: HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
            completed_demand: None,
        }),
        HeadlessPreviewCandidate::DroppedLate => Ok(HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::DroppedLate,
            binding: HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
            completed_demand: None,
        }),
        HeadlessPreviewCandidate::Unavailable(_) => Ok(HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::Unavailable,
            binding: HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
            completed_demand: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    fn test_realtime_driver() -> HeadlessRealtimePlaybackDriver {
        HeadlessRealtimePlaybackDriver {
            absolute_deadline: None,
            last_interval_finished_at: None,
            thread_scheduling: PlaybackThreadScheduling::default(),
            candidate_binding: None,
            candidate_output_binding: None,
            candidate_status: HeadlessGpuCandidateStatus::Loading,
            boundary_picture: None,
            prepared_successor_intent: None,
            timing: HeadlessRealtimeCoordinatorTiming::default(),
        }
    }

    #[test]
    fn video_only_terminal_demand_records_retained_stale_without_fabricating_ready() {
        let mut state = AppState::new();
        state.set_playback_frame_running(9);
        let target = HeadlessGpuCandidateIntent::from_state(&state);
        let current = HeadlessGpuCandidateIntent { pending_demand: None, ..target };

        let sample = resolved_headless_recovery_terminal_sample(
            false,
            target,
            current,
            true,
            HeadlessGpuCandidateStatus::DroppedLate,
        )
        .expect("resolved video demand may complete as an observed stale interval");
        assert_eq!(
            sample,
            HeadlessPreviewSample {
                current_gpu_ready: false,
                stale_output_available: true,
                unavailable: false,
            }
        );
        assert!(
            resolved_headless_recovery_terminal_sample(
                true,
                target,
                current,
                true,
                HeadlessGpuCandidateStatus::DroppedLate,
            )
            .is_none(),
            "audio-qualified playback must not advance without exact picture readiness"
        );
        assert!(
            resolved_headless_recovery_terminal_sample(
                false,
                target,
                target,
                true,
                HeadlessGpuCandidateStatus::DroppedLate,
            )
            .is_none(),
            "an unresolved exact demand must retain its bounded presentation opportunity"
        );
    }

    #[test]
    fn audio_master_does_not_renew_a_terminally_late_picture() {
        assert!(!headless_terminal_picture_recovery_required(
            true,
            HeadlessGpuCandidateStatus::DroppedLate,
            false,
            false,
        ));
        assert!(headless_terminal_picture_recovery_required(
            false,
            HeadlessGpuCandidateStatus::DroppedLate,
            false,
            false,
        ));
        assert!(headless_terminal_picture_recovery_required(
            true,
            HeadlessGpuCandidateStatus::Ready,
            true,
            false,
        ));
        assert!(!headless_terminal_picture_recovery_required(
            false,
            HeadlessGpuCandidateStatus::DroppedLate,
            false,
            true,
        ));
    }

    #[test]
    fn audio_master_runtime_drop_retains_stale_picture_without_fabricating_ready() {
        let mut state = AppState::new();
        state.set_playback_frame_running(9);
        let target = HeadlessGpuCandidateIntent::from_state(&state);
        let resolved = HeadlessGpuCandidateIntent { pending_demand: None, ..target };

        assert_eq!(
            resolved_headless_realtime_terminal_sample(
                target,
                resolved,
                true,
                HeadlessGpuCandidateStatus::DroppedLate,
            ),
            Some(HeadlessPreviewSample {
                current_gpu_ready: false,
                stale_output_available: true,
                unavailable: false,
            })
        );
        assert!(
            resolved_headless_realtime_terminal_sample(
                target,
                resolved,
                false,
                HeadlessGpuCandidateStatus::DroppedLate,
            )
            .is_none(),
            "runtime A/V playback cannot advance a dropped picture without a retained physical output"
        );
        assert!(
            resolved_headless_realtime_terminal_sample(
                target,
                resolved,
                true,
                HeadlessGpuCandidateStatus::Unavailable,
            )
            .is_none(),
            "a decode failure is not an ordinary video deadline drop"
        );
    }

    #[test]
    fn dropped_picture_recovery_has_one_short_nonrenewable_deadline() {
        let observed_at = Instant::now();
        let outer_deadline = observed_at + Duration::from_secs(5);
        assert_eq!(
            dropped_picture_recovery_deadline(
                observed_at,
                outer_deadline,
                Duration::from_millis(16).as_nanos() as u64,
            ),
            Some(observed_at + Duration::from_millis(16))
        );

        let near_outer_deadline = observed_at + Duration::from_micros(750);
        assert_eq!(
            dropped_picture_recovery_deadline(
                observed_at,
                near_outer_deadline,
                Duration::from_millis(16).as_nanos() as u64,
            ),
            Some(near_outer_deadline),
            "the outer interval can only shorten recovery authority"
        );
        assert_eq!(
            dropped_picture_recovery_deadline(observed_at, observed_at, 16_000_000),
            None,
            "an exhausted outer deadline cannot be renewed"
        );
        assert_eq!(
            dropped_picture_recovery_deadline(observed_at, outer_deadline, 0),
            Some(observed_at + HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT),
            "zero-grace policies retain only the coordinator's bounded poll quantum"
        );
    }

    #[test]
    fn published_degraded_ticket_cannot_become_a_ready_interval_fact() {
        use mondrian_playback::FramePresentationQuality;
        for quality in [
            FramePresentationQuality::Ready,
            FramePresentationQuality::Degraded,
        ] {
            let mut state = AppState::new();
            state.set_playback_frame_running(4);
            let intent = HeadlessGpuCandidateIntent::from_state(&state);
            let ticket = state.playback_frame_presentation_ticket(quality).expect("ticket");
            let publication = state.finalize_frame_presentation(
                Some(ticket),
                super::super::playback::FramePresentationPublication::prepared(|| {}),
            );
            let super::super::playback::FramePresentationDisposition::Presented(receipt) =
                publication
            else {
                panic!("expected an accepted presentable ticket: {publication:?}");
            };
            assert_eq!(
                receipt.delivery().identity(),
                intent.pending_demand.expect("demand")
            );
            let mut binding = None;
            apply_headless_candidate_binding(
                &mut binding,
                intent,
                ready_headless_candidate_binding(intent, Some(receipt.delivery().identity())),
            );
            for output in [
                HeadlessGpuCandidateStatus::Ready,
                HeadlessGpuCandidateStatus::QueuedReady,
            ] {
                let status = headless_published_candidate_status(output, Some(receipt));
                if quality == FramePresentationQuality::Degraded {
                    assert_eq!(status, HeadlessGpuCandidateStatus::PresentedDegraded);
                    assert_eq!(
                        resolved_headless_realtime_terminal_sample(
                            intent,
                            HeadlessGpuCandidateIntent { pending_demand: None, ..intent },
                            true,
                            status,
                        ),
                        Some(HeadlessPreviewSample {
                            current_gpu_ready: false,
                            stale_output_available: true,
                            unavailable: false,
                        }),
                        "a presented degraded frame must remain non-ready without becoming a decode failure",
                    );
                    assert!(!should_attempt_headless_gpu_candidate(
                        status,
                        binding,
                        HeadlessGpuCandidateIntent { pending_demand: None, ..intent },
                        PlaybackPreviewPumpOutcome::default(),
                    ));
                }
                assert_eq!(
                    headless_candidate_is_ready_for_sample(status, binding, intent, true),
                    quality == FramePresentationQuality::Ready,
                    "ordinary/queue publication must preserve the Engine's actual delivery kind"
                );
            }
        }
    }

    #[test]
    fn completed_demand_survives_the_quality_generation_it_atomically_selected() {
        let mut state = AppState::new();
        state.set_playback_frame_running(11);
        let sampled = HeadlessGpuCandidateIntent::from_state(&state);
        let demand = sampled.pending_demand.expect("timed playback demand");
        let attempt = HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::Ready,
            binding: HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::NonGpu,
            completed_demand: Some(demand),
        };

        assert_eq!(
            completed_headless_candidate_sample(&attempt, sampled, true),
            Some(HeadlessPreviewSample {
                current_gpu_ready: true,
                stale_output_available: true,
                unavailable: false,
            }),
            "the just-presented sampled demand remains an interval fact even if delivery changes the next quality generation"
        );
        assert_eq!(
            completed_headless_candidate_sample(
                &attempt,
                HeadlessGpuCandidateIntent {
                    pending_demand: None,
                    ..sampled
                },
                true,
            ),
            None,
            "a retained physical output cannot fabricate completion without the exact sampled demand"
        );
    }

    #[test]
    fn ready_output_requires_the_exact_pending_demand_receipt() {
        let mut state = AppState::new();
        state.test_set_sequence(Some(mondrian_timeline::Sequence::new("Demand receipt")));
        state.set_playback_frame_running(11);
        let attempted = HeadlessGpuCandidateIntent::from_state(&state);
        let pending = attempted.pending_demand.expect("timed playback demand");

        assert_eq!(
            ready_headless_candidate_binding(attempted, Some(pending)),
            HeadlessGpuCandidateBindingUpdate::SatisfiedIntent
        );
        assert_eq!(
            ready_headless_candidate_binding(attempted, None),
            HeadlessGpuCandidateBindingUpdate::RetryCurrentIntent,
            "a visible output cannot fabricate completion of a pending demand"
        );
        state.seek(12).expect("replacement demand");
        let replacement = state
            .pending_playback_frame_demand_identity()
            .expect("replacement playback demand");
        assert_ne!(replacement, pending);
        assert_eq!(
            ready_headless_candidate_binding(attempted, Some(replacement)),
            HeadlessGpuCandidateBindingUpdate::RetryCurrentIntent,
            "another demand's receipt cannot satisfy the sampled intent"
        );
        assert_eq!(
            ready_headless_candidate_binding(
                HeadlessGpuCandidateIntent { pending_demand: None, ..attempted },
                None,
            ),
            HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
            "a stopped or already-consumed intent may use exact physical-current evidence"
        );
    }

    #[test]
    fn boundary_late_receipt_survives_its_own_quality_transition() {
        use mondrian_playback::{
            FrameDeliveryCandidate, FrameDeliveryKind, PlaybackEngine, PlaybackPolicy,
        };
        struct TerminalAdapter;
        impl PlaybackPreviewAdapter for TerminalAdapter {
            fn poll_playback_work(
                &self,
                pending: Option<mondrian_playback::FrameDemandIdentity>,
                _: super::super::playback_preview::PreviewTransportIntent,
            ) -> super::super::playback_preview::PreviewWorkPoll {
                super::super::playback_preview::PreviewWorkPoll {
                    frame_delivery_candidates: vec![FrameDeliveryCandidate::for_demand(
                        pending.expect("live production demand"),
                        FrameDeliveryKind::Late,
                    )],
                    ..Default::default()
                }
            }
            fn video_preroll(
                &self,
                _: super::super::preview_runtime::PreviewVideoPrerollRequest<'_>,
            ) -> Option<super::super::playback_preview::PreviewVideoPreroll> {
                None
            }
        }
        let mut state = AppState::new();
        state.playback_engine = PlaybackEngine::new(
            state.playback_engine.snapshot().position.time_base,
            PlaybackPolicy {
                pressure_window: 1,
                pressure_threshold: 1,
                ..Default::default()
            },
        )
        .expect("production engine with one-observation pressure window");
        state.set_playback_frame_running(9);
        state
            .playback_engine
            .complete_priming(
                mondrian_playback::ClockMaster::Synthetic,
                state.playback_engine.monotonic_high_water(),
            )
            .expect("timed playback");
        let before = HeadlessGpuCandidateIntent::from_state(&state);
        let (outcome, terminal) = pump_headless_boundary_preview(&mut state, &TerminalAdapter);
        let after = HeadlessGpuCandidateIntent::from_state(&state);
        assert!(
            outcome.accepted_delivery.is_some(),
            "real Playback accepted the terminal receipt"
        );
        assert_eq!((before.epoch, before.frame), (after.epoch, after.frame));
        assert!(after.quality_revision > before.quality_revision);
        assert!(after.pending_demand.is_none());
        assert_eq!(
            terminal,
            Some(HeadlessGpuCandidateStatus::DroppedLate),
            "quality selection must not erase the terminal receipt needed for bounded recovery"
        );
    }

    #[test]
    fn accepted_terminal_delivery_survives_a_later_candidate_completion() {
        let mut state = AppState::new();
        state.set_playback_frame_running(9);
        let intent = HeadlessGpuCandidateIntent::from_state(&state);
        let demand = intent.pending_demand.expect("timed playback demand");

        assert_eq!(
            accepted_headless_terminal_status(
                intent,
                Some(mondrian_playback::FrameDeliveryCandidate::for_demand(
                    demand,
                    mondrian_playback::FrameDeliveryKind::Late,
                )),
            ),
            Some(HeadlessGpuCandidateStatus::DroppedLate)
        );
        assert_eq!(
            accepted_headless_terminal_status(
                HeadlessGpuCandidateIntent { frame: 10, ..intent },
                Some(mondrian_playback::FrameDeliveryCandidate::for_demand(
                    demand,
                    mondrian_playback::FrameDeliveryKind::Late,
                )),
            ),
            None,
            "a terminal receipt must never bind to another frame"
        );
    }

    #[test]
    fn completed_gpu_terminal_delivery_cannot_be_reinterpreted_as_ready() {
        assert_eq!(
            headless_terminal_delivery_status(mondrian_playback::FrameDeliveryKind::Late),
            HeadlessGpuCandidateStatus::DroppedLate
        );
        for kind in [
            mondrian_playback::FrameDeliveryKind::StaleAvailable,
            mondrian_playback::FrameDeliveryKind::Blocked,
            mondrian_playback::FrameDeliveryKind::Canceled,
            mondrian_playback::FrameDeliveryKind::Failed,
        ] {
            assert_eq!(
                headless_terminal_delivery_status(kind),
                HeadlessGpuCandidateStatus::Unavailable
            );
        }
    }

    #[test]
    fn av_audio_start_waits_for_the_first_physical_successor() {
        assert!(!headless_av_requires_successor_gate(true, false));
        assert!(!headless_av_requires_successor_gate(false, true));
        assert!(headless_av_requires_successor_gate(true, true));
        assert!(!headless_av_successor_gate_satisfied(None, false));
        assert!(!headless_av_successor_gate_satisfied(
            Some(mondrian_playback::ClockMaster::Synthetic),
            false
        ));
        assert!(headless_av_successor_gate_satisfied(
            Some(mondrian_playback::ClockMaster::Synthetic),
            true
        ));
        assert!(headless_av_successor_gate_satisfied(
            Some(mondrian_playback::ClockMaster::AudioDevice),
            false
        ));
        assert_eq!(
            headless_av_audio_pump_mode(Some(mondrian_playback::ClockMaster::Synthetic), false),
            HeadlessAvAudioPumpMode::PrerollWithoutClockCommit,
            "a closed video gate must keep filling inactive PCM without publishing an Audio clock"
        );
        assert_eq!(
            headless_av_audio_pump_mode(Some(mondrian_playback::ClockMaster::Synthetic), true),
            HeadlessAvAudioPumpMode::ObserveClock
        );
        assert_eq!(
            headless_av_audio_pump_mode(Some(mondrian_playback::ClockMaster::AudioDevice), false),
            HeadlessAvAudioPumpMode::ObserveClock,
            "an already authoritative physical clock must continue to be serviced"
        );
    }

    #[test]
    fn boundary_candidate_work_is_not_evidence_of_an_attempt_for_the_previous_frame() {
        let mut timing = HeadlessRealtimeCoordinatorTiming::default();
        let sample = HeadlessPreviewSample {
            current_gpu_ready: false,
            stale_output_available: true,
            unavailable: false,
        };
        let mut interval = HeadlessRealtimeIntervalTiming::default();
        interval.candidate.observe(Duration::from_micros(10), None);
        for before in [false, true] {
            timing.record_interval(
                sample,
                HeadlessGpuCandidateStatus::InFlight,
                before,
                1,
                interval,
            );
        }
        assert_eq!(timing.candidate_attempts, 2);
        assert_eq!(timing.stale_without_candidate_attempt, 1);
        assert_eq!(timing.stale_after_candidate_attempt, 1);
    }

    #[test]
    fn professional_timing_window_drops_recovery_interval_history() {
        let mut timing = HeadlessRealtimeCoordinatorTiming {
            intervals: 74,
            stale_intervals: 3,
            candidate_attempts: 81,
            advanced_frames: 74,
            non_unit_frame_advances: 1,
            maximum_frame_advance: 2,
            stale_bursts: 2,
            max_consecutive_stale: 2,
            current_consecutive_stale: 1,
            ..Default::default()
        };

        timing.begin_observation_window();

        assert_eq!(timing.intervals, 0);
        assert_eq!(timing.stale_intervals, 0);
        assert_eq!(timing.candidate_attempts, 0);
        assert_eq!(timing.advanced_frames, 0);
        assert_eq!(timing.non_unit_frame_advances, 0);
        assert_eq!(timing.maximum_frame_advance, 0);
        assert_eq!(timing.stale_bursts, 0);
        assert_eq!(timing.max_consecutive_stale, 0);
        assert_eq!(timing.current_consecutive_stale, 0);
    }
    #[test]
    fn av_audio_start_waits_for_immediate_successor_and_cold_media_residency() {
        assert!(!headless_av_startup_horizon_ready(false, false));
        assert!(!headless_av_startup_horizon_ready(true, false));
        assert!(!headless_av_startup_horizon_ready(false, true));
        assert!(headless_av_startup_horizon_ready(true, true));
    }

    #[test]
    fn distant_lookahead_cannot_execute_on_the_audio_device_coordinator() {
        assert!(headless_may_stage_missing_distant_lookahead(None));
        assert!(headless_may_stage_missing_distant_lookahead(Some(
            mondrian_playback::ClockMaster::Synthetic
        )));
        assert!(!headless_may_stage_missing_distant_lookahead(Some(
            mondrian_playback::ClockMaster::AudioDevice
        )));
    }

    #[test]
    fn av_completion_requires_new_callback_progress_on_the_same_stream() {
        assert!(headless_audio_observation_advanced((7, 512), (7, 1_024)));
        assert!(!headless_audio_observation_advanced((7, 512), (7, 512)));
        assert!(!headless_audio_observation_advanced((7, 512), (7, 256)));
        assert!(!headless_audio_observation_advanced((7, 512), (8, 1_024)));
    }

    #[test]
    fn audio_retarget_gets_one_exact_demand_for_the_remaining_recovery_window() {
        let mut state = AppState::new();
        let mut sequence = mondrian_timeline::Sequence::new("audio-retarget-recovery");
        let time_base = sequence.time_base();
        let clip = mondrian_timeline::Clip::new_solid_color(
            mondrian_core::types::AssetId::new(),
            mondrian_core::types::Color::from_rgba8(255, 0, 0, 255),
            mondrian_core::TimelineTime::new(0, 1).expect("zero time"),
            mondrian_core::TimelineTime::new(100 * time_base.num, time_base.den)
                .expect("test duration"),
        )
        .expect("test clip");
        sequence.video_tracks[0].add_clip(clip).expect("add test clip");
        state.test_set_active_sequence(sequence.id);
        state.test_set_default_sequence(sequence.id);
        state.test_set_sequences(vec![sequence.clone()]);
        state.test_set_sequence(Some(sequence));
        state.set_playback_frame_running(4);
        assert!(!state.observe_viewer_frame_delivery(mondrian_playback::FrameDeliveryKind::Ready));
        let priming_demand = state
            .playback_engine
            .frame_demand()
            .map(|demand| demand.identity())
            .expect("priming demand");
        assert!(state.observe_video_preroll_at_wall(
            priming_demand,
            0,
            0,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            state.playback_observation_instant_anchor,
        ));
        state.playback_observation_instant_anchor = Instant::now() - Duration::from_millis(100);
        let _ = state.advance_playback_clock_at(Instant::now());
        let current = HeadlessGpuCandidateIntent::from_state(&state);
        let original_demand = current.pending_demand.expect("original demand");
        let playback_before = state.playback_engine.snapshot();
        let reissued = reissue_headless_av_audio_retarget(
            &mut state,
            current,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("bounded Audio retarget demand");

        assert_eq!(state.playback_engine.snapshot(), playback_before);
        assert_eq!(reissued.epoch, current.epoch);
        assert_eq!(reissued.frame, current.frame);
        assert_eq!(reissued.quality_revision, current.quality_revision);
        assert_ne!(reissued.pending_demand, Some(original_demand));
    }

    #[test]
    fn completed_interval_keeps_its_pre_boundary_picture_proof() {
        let presented = HeadlessPreviewSample {
            current_gpu_ready: true,
            stale_output_available: true,
            unavailable: false,
        };
        let successor_loading = HeadlessPreviewSample {
            current_gpu_ready: false,
            stale_output_available: true,
            unavailable: false,
        };

        assert_eq!(
            completed_headless_interval_sample(Some(presented), successor_loading),
            presented
        );
        assert_eq!(
            completed_headless_interval_sample(None, successor_loading),
            successor_loading
        );

        let mut retained = None;
        retain_headless_interval_picture(&mut retained, successor_loading);
        assert_eq!(retained, None);
        retain_headless_interval_picture(&mut retained, presented);
        retain_headless_interval_picture(&mut retained, successor_loading);
        assert_eq!(retained, Some(presented));
    }

    #[test]
    fn boundary_ready_receipt_survives_quality_rotation_once_for_the_same_coordinate() {
        let mut state = AppState::new();
        state.set_playback_frame_running(23);
        let attempted = HeadlessGpuCandidateIntent::from_state(&state);
        let completed_demand = attempted.pending_demand.expect("boundary demand");
        let attempt = HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::Ready,
            binding: HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::NonGpu,
            completed_demand: Some(completed_demand),
        };
        let mut driver = test_realtime_driver();

        driver.retain_boundary_attempt(attempted, &attempt, true);
        let policy_advanced = HeadlessGpuCandidateIntent {
            quality_revision: attempted.quality_revision + 1,
            pending_demand: None,
            ..attempted
        };
        assert_eq!(
            driver.take_boundary_picture(policy_advanced.epoch, policy_advanced.frame),
            Some(HeadlessBoundaryPictureOutcome::Presented(
                HeadlessPreviewSample {
                    current_gpu_ready: true,
                    stale_output_available: true,
                    unavailable: false,
                }
            )),
            "the completed boundary picture closes its coordinate even when that delivery selected the next quality generation"
        );
        assert_eq!(
            driver.take_boundary_picture(policy_advanced.epoch, policy_advanced.frame),
            None,
            "a boundary receipt is an interval fact and cannot be reused"
        );

        let mismatched_attempt = HeadlessGpuCandidateAttempt { completed_demand: None, ..attempt };
        driver.retain_boundary_attempt(attempted, &mismatched_attempt, true);
        assert_eq!(
            driver.take_boundary_picture(attempted.epoch, attempted.frame),
            None,
            "physical output without the exact demand receipt cannot create a boundary picture"
        );
    }

    #[test]
    fn boundary_terminal_receipt_becomes_stale_or_fails_closed() {
        let mut state = AppState::new();
        state.set_playback_frame_running(23);
        let intent = HeadlessGpuCandidateIntent::from_state(&state);
        let mut driver = test_realtime_driver();

        let late_attempt = HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::DroppedLate,
            binding: HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::Preserve,
            completed_demand: None,
        };
        driver.retain_boundary_attempt(intent, &late_attempt, true);
        assert_eq!(
            driver.take_boundary_picture(intent.epoch, intent.frame),
            Some(HeadlessBoundaryPictureOutcome::Presented(
                HeadlessPreviewSample {
                    current_gpu_ready: false,
                    stale_output_available: true,
                    unavailable: false,
                }
            )),
            "an exact late attempt retains the prior physical picture without fabricating Ready"
        );

        let demand_consumed = HeadlessGpuCandidateIntent { pending_demand: None, ..intent };
        driver.retain_boundary_attempt(demand_consumed, &late_attempt, true);
        assert_eq!(
            driver.take_boundary_picture(intent.epoch, intent.frame),
            None,
            "a terminal attempt without an exact pending demand cannot create a boundary receipt"
        );

        driver.retain_boundary_terminal(intent, HeadlessGpuCandidateStatus::DroppedLate, false);
        assert_eq!(
            driver.take_boundary_picture(intent.epoch, intent.frame),
            Some(HeadlessBoundaryPictureOutcome::Terminal(
                HeadlessGpuCandidateStatus::DroppedLate
            )),
            "a late receipt without a retained physical picture must fail closed"
        );

        driver.retain_boundary_terminal(intent, HeadlessGpuCandidateStatus::Unavailable, true);
        assert_eq!(
            driver.take_boundary_picture(intent.epoch, intent.frame),
            Some(HeadlessBoundaryPictureOutcome::Terminal(
                HeadlessGpuCandidateStatus::Unavailable
            )),
            "a decode failure cannot be reclassified as an ordinary stale interval"
        );
    }

    #[test]
    fn boundary_picture_cannot_cross_a_transport_coordinate() {
        let mut state = AppState::new();
        state.set_playback_frame_running(23);
        let attempted = HeadlessGpuCandidateIntent::from_state(&state);
        let attempt = HeadlessGpuCandidateAttempt {
            status: HeadlessGpuCandidateStatus::Ready,
            binding: HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
            output_binding: HeadlessGpuCandidateOutputBindingUpdate::NonGpu,
            completed_demand: attempted.pending_demand,
        };
        let mut driver = test_realtime_driver();

        driver.retain_boundary_attempt(attempted, &attempt, false);
        assert_eq!(
            driver.take_boundary_picture(attempted.epoch, attempted.frame + 1),
            None
        );
        assert_eq!(
            driver.take_boundary_picture(attempted.epoch, attempted.frame),
            None,
            "a coordinate mismatch invalidates rather than defers stale evidence"
        );
    }

    #[test]
    fn current_gpu_observation_upgrades_an_attempt_after_demand_consumption() {
        let intent = HeadlessGpuCandidateIntent {
            epoch: HeadlessGpuCandidateIntent::from_state(&AppState::new()).epoch,
            quality_revision: 3,
            frame: 41,
            pending_demand: None,
        };
        let mut binding = None;
        apply_headless_candidate_binding(
            &mut binding,
            intent,
            HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
        );
        assert!(!headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            intent,
            true
        ));
        assert!(!headless_recovery_may_finish_without_ready(
            true, intent, intent
        ));
        // This update is issued only by the production presentation adapter
        // after it has matched the exact semantic and physical current output.
        apply_headless_candidate_binding(
            &mut binding,
            intent,
            HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
        );
        assert!(headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            intent,
            true
        ));
        assert!(!headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            intent,
            false
        ));
        assert!(!headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            HeadlessGpuCandidateIntent { frame: 42, ..intent },
            true
        ));
    }

    #[test]
    fn post_consumption_ready_preserves_the_sampled_pending_demand_identity() {
        let mut state = AppState::new();
        state.set_playback_frame_running(4);
        let sampled = HeadlessGpuCandidateIntent::from_state(&state);
        assert!(sampled.pending_demand.is_some());
        let consumed = HeadlessGpuCandidateIntent { pending_demand: None, ..sampled };
        let mut binding = None;

        apply_headless_candidate_binding(
            &mut binding,
            sampled,
            HeadlessGpuCandidateBindingUpdate::AttemptedIntent,
        );
        apply_headless_candidate_binding(
            &mut binding,
            consumed,
            HeadlessGpuCandidateBindingUpdate::SatisfiedIntent,
        );

        assert_eq!(
            binding,
            Some(HeadlessGpuCandidateBinding {
                intent: sampled,
                state: HeadlessGpuCandidateBindingState::Satisfied,
            })
        );
        assert!(headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            sampled,
            true,
        ));
        assert!(binding.is_some_and(|binding| binding.covers_current(consumed)));

        let policy_advanced = HeadlessGpuCandidateIntent {
            quality_revision: sampled.quality_revision + 1,
            pending_demand: None,
            ..sampled
        };
        assert!(
            !binding.is_some_and(|binding| binding.covers_current(policy_advanced)),
            "historical presentation cannot satisfy another quality revision"
        );
        assert!(!binding.is_some_and(|binding| binding.covers_current(
            HeadlessGpuCandidateIntent {
                pending_demand: sampled.pending_demand,
                ..policy_advanced
            }
        )));
        assert!(!binding.is_some_and(|binding| binding.covers_current(
            HeadlessGpuCandidateIntent {
                quality_revision: sampled.quality_revision - 1,
                pending_demand: None,
                ..sampled
            }
        )));
    }

    #[test]
    fn settled_picture_preserves_only_the_verified_exact_physical_binding() {
        let intent = HeadlessGpuCandidateIntent {
            epoch: HeadlessGpuCandidateIntent::from_state(&AppState::new()).epoch,
            quality_revision: 3,
            frame: 41,
            pending_demand: None,
        };
        let binding = HeadlessGpuCandidateBinding {
            intent,
            state: HeadlessGpuCandidateBindingState::Satisfied,
        };
        let output_key = super::super::preview_execution::PreviewOutputKey::new(
            mondrian_core::SequenceId::new(),
            64,
            64,
            super::super::preview_execution::PreviewSemanticIdentity::from_test_fingerprint(
                [7; 32],
            ),
        );
        let mut evidence = HeadlessSettledPictureEvidence::from_prepared(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            output_key.clone(),
            intent,
            true,
            true,
        )
        .expect("verified preparation must preserve its exact physical binding");
        assert!(HeadlessSettledPictureEvidence::from_prepared(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            output_key.clone(),
            intent,
            false,
            true,
        )
        .is_none());
        assert!(HeadlessSettledPictureEvidence::from_prepared(
            HeadlessGpuCandidateStatus::Ready,
            binding,
            output_key,
            intent,
            true,
            false,
        )
        .is_none());
        // A fresh scheduling driver has no proof; the settled session retains
        // the exact already-presented frame instead of presenting it again.
        assert!(!headless_candidate_is_ready_for_sample(
            HeadlessGpuCandidateStatus::Ready,
            None,
            intent,
            true
        ));
        assert!(evidence.matches(intent, true, true, true));
        for changed in [
            HeadlessGpuCandidateIntent { frame: 42, ..intent },
            HeadlessGpuCandidateIntent { quality_revision: 4, ..intent },
            HeadlessGpuCandidateIntent {
                epoch: HeadlessGpuCandidateIntent::from_state(&AppState::new()).epoch,
                ..intent
            },
        ] {
            assert!(!evidence.matches(changed, true, true, true));
        }
        for (preview, physical, healthy) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            assert!(!evidence.matches(intent, preview, physical, healthy));
        }
        evidence.binding.state = HeadlessGpuCandidateBindingState::Attempted;
        assert!(!evidence.matches(intent, true, true, true));
    }

    #[test]
    fn exact_av_recovery_requires_physical_audio_and_on_time_current_picture() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(1);
        let ready = HeadlessPreviewSample {
            current_gpu_ready: true,
            stale_output_available: false,
            unavailable: false,
        };
        assert!(!headless_av_recovery_ready(ready, None, now, deadline));
        assert!(!headless_av_recovery_ready(
            ready,
            Some(mondrian_playback::ClockMaster::Synthetic),
            now,
            deadline
        ));
        assert!(!headless_av_recovery_ready(
            HeadlessPreviewSample {
                current_gpu_ready: false,
                stale_output_available: true,
                unavailable: false
            },
            Some(mondrian_playback::ClockMaster::AudioDevice),
            now,
            deadline
        ));
        assert!(!headless_av_recovery_ready(
            HeadlessPreviewSample { unavailable: true, ..ready },
            Some(mondrian_playback::ClockMaster::AudioDevice),
            now,
            deadline
        ));
        assert!(headless_av_recovery_ready(
            ready,
            Some(mondrian_playback::ClockMaster::AudioDevice),
            now,
            deadline
        ));
        assert!(!headless_av_recovery_ready(
            ready,
            Some(mondrian_playback::ClockMaster::AudioDevice),
            deadline,
            deadline
        ));
    }

    #[test]
    #[ignore = "requires a real GPU adapter"]
    fn partial_preview_startup_keeps_existing_gpu_owner() {
        let deadline = Instant::now() + Duration::from_secs(15);
        let gpu = HeadlessViewerGpuAdapter::new().unwrap_or_else(|failure| {
            panic!(
                "real GPU creation failed: {:#}",
                failure.into_closed_error(deadline)
            );
        });
        let result =
            HeadlessRealtimePlaybackSession::with_gpu_adapter_and_preview_factory(gpu, || {
                HeadlessPreviewRuntime::try_start_with_checkpoint_for_test(0, |stage| {
                    if stage == super::super::preview_runtime::PreviewStartupCheckpoint::CpuFallback
                    {
                        panic!("partial Preview with existing GPU");
                    }
                })
            });
        let failure = match result {
            Err(failure) => failure,
            Ok(session) => {
                let _ = session.into_shutdown_owners().shutdown_until(deadline);
                panic!("constructor checkpoint not reached");
            }
        };
        let (diagnostic, receipt) = failure.shutdown_until(deadline);
        assert!(diagnostic.to_string().contains("partial Preview with existing GPU"));
        assert!(receipt.preview.is_none());
        assert!(receipt.preview_startup.is_some());
        assert!(matches!(
            receipt.gpu,
            super::super::headless_execution_startup::HeadlessStartupGpuShutdownEvidence::Adapter(
                _
            )
        ));
        assert!(receipt.all_created_resources_released(), "{receipt:?}");
    }

    use super::*;

    #[test]
    #[ignore = "requires a real local GPU"]
    fn headless_startup_binding_failure_and_panic_keep_the_complete_pair() {
        for panic in [false, true] {
            let preview = HeadlessPreviewRuntime::new();
            let gpu = HeadlessViewerGpuAdapter::new().expect("real GPU");
            let result = HeadlessRealtimePlaybackSession::bind(preview, gpu, |preview, gpu| {
                configure_headless_gpu_decode_admission(preview, gpu)?;
                assert!(!panic, "injected decoder binding panic");
                anyhow::bail!("injected decoder binding error");
            });
            let failure = match result {
                Err(failure) => failure,
                Ok(_) => panic!("fault not reached"),
            };
            let (diagnostic, receipt) =
                failure.shutdown_until(Instant::now() + Duration::from_secs(10));
            assert!(format!("{diagnostic:#}").contains("injected decoder binding"));
            assert!(receipt.preview.as_ref().expect("actual Preview").all_workers_terminated());
            assert!(receipt.all_created_resources_released(), "{receipt:?}");
            assert!(matches!(
                receipt.gpu,
                crate::app::headless_execution_startup::HeadlessStartupGpuShutdownEvidence::Adapter(
                    _
                )
            ));
        }
    }

    #[test]
    fn non_gpu_output_is_an_explicit_usable_binding() {
        let preview = HeadlessPreviewRuntime::new();
        assert!(headless_candidate_output_binding_matches(
            Some(&HeadlessGpuCandidateOutputBinding::NonGpu),
            &preview,
        ));
        assert!(!headless_candidate_output_binding_matches(None, &preview));
    }

    #[test]
    fn preview_backlog_never_waits_before_the_next_bounded_drain() {
        let now = Instant::now();
        assert_eq!(
            headless_preview_wait_budget(now + Duration::from_secs(1), now, true),
            None
        );
        assert_eq!(headless_preview_wait_budget(now, now, false), None);
        assert_eq!(
            headless_preview_wait_budget(now + Duration::from_secs(1), now, false),
            Some(HEADLESS_PREVIEW_CLOCK_TICK_MAX_WAIT)
        );
    }

    #[test]
    fn stage_timing_compares_nanoseconds_with_the_engine_frame_period() {
        for (grid, rate) in [
            (
                mondrian_core::Rational::new(1, 24),
                mondrian_playback::PlaybackRate::FORWARD_1X,
            ),
            (
                mondrian_core::Rational::new(1001, 30000),
                mondrian_playback::PlaybackRate::FORWARD_1X,
            ),
            (
                mondrian_core::Rational::new(1, 60),
                mondrian_playback::PlaybackRate::FORWARD_1X,
            ),
        ] {
            let engine = mondrian_playback::PlaybackEngine::new(
                grid,
                mondrian_playback::PlaybackPolicy::default(),
            )
            .expect("valid grid");
            assert_eq!(engine.snapshot().rate, rate);
            let mut interval = HeadlessRealtimeIntervalTiming::for_engine(&engine).unwrap();
            let period = engine.frame_period().unwrap();
            for elapsed in [
                period - Duration::from_nanos(1),
                period,
                period + Duration::from_nanos(1),
            ] {
                interval.total.observe(elapsed, interval.frame_period_ns);
            }
            assert_eq!(interval.total.observations, 3);
            assert_eq!(interval.total.above_frame_interval, 1);
            assert_eq!(interval.frame_period_ns, Some(period.as_nanos()));
        }
    }

    #[test]
    fn stage_cpu_timing_preserves_the_slow_invocations_cpu_pair_when_merging() {
        let mut busy =
            HeadlessRealtimeStageTiming { cpu_probe_observations: 4, ..Default::default() };
        busy.retain_cpu_sample(HeadlessStageCpuSample {
            wall_us: 8_000,
            thread_cpu_us: 7_000,
            ..Default::default()
        });
        let mut delayed = HeadlessRealtimeStageTiming {
            cpu_probe_observations: 2,
            cpu_probe_errors: 1,
            ..Default::default()
        };
        delayed.retain_cpu_sample(HeadlessStageCpuSample {
            wall_us: 28_000,
            thread_cpu_us: 1_000,
            ..Default::default()
        });
        for (mut aggregate, interval) in [(busy, delayed), (delayed, busy)] {
            aggregate.merge(interval);
            let sample = aggregate.slowest_cpu_sample.expect("paired observation");
            assert_eq!((sample.wall_us, sample.thread_cpu_us), (28_000, 1_000));
            assert_eq!(aggregate.cpu_probe_observations, 6);
            assert_eq!(aggregate.cpu_probe_errors, 1);
        }
    }

    #[test]
    fn video_only_interval_does_not_fabricate_an_audio_stage_observation() {
        let mut state = AppState::new();
        let mut timing = HeadlessRealtimeIntervalTiming::default();

        pump_headless_realtime_audio(&mut state, false, &mut timing)
            .expect("video-only pre-clock stage");

        assert_eq!(timing.audio_pump.observations, 0);
    }

    #[test]
    fn video_only_before_picture_pump_does_not_fabricate_an_audio_stage_observation() {
        let mut state = AppState::new();
        let mut timing = HeadlessRealtimeIntervalTiming::default();

        pump_headless_realtime_audio_before_picture(&mut state, false, &mut timing)
            .expect("video-only pre-clock fill");

        assert_eq!(timing.audio_pump.observations, 0);
    }

    #[test]
    fn terminal_owner_projection_clears_only_proven_closed_domains() {
        let running = HeadlessEnduranceOwnerSnapshot {
            playback_pending: 1,
            other_queue_depth: 4,
            owned_resource_units: 9,
            gpu_device_losses: 2,
            gpu_fatal_errors: 1,
            other_fatal_errors: 2,
            app_background: AppBackgroundEnduranceSnapshot::default(),
            fatal_error_total: 3,
            owner_capture_failed: false,
        };

        let closed = running
            .after_shutdown(HeadlessEnduranceShutdownProjection {
                playback_owner_consumed: true,
                preview_closed: true,
                audio_closed: true,
                app_residual_owners_closed: true,
                app_background: Some(AppBackgroundEnduranceSnapshot::default()),
                gpu_closed: true,
                gpu_device_losses: 2,
                gpu_fatal_errors: 1,
                transport_shutdown_failed: false,
            })
            .expect("clean terminal projection");
        assert_eq!(closed.playback_pending, 0);
        assert_eq!(closed.other_queue_depth, 0);
        assert_eq!(closed.owned_resource_units, 0);
        assert_eq!(closed.gpu_device_losses, 2);
        assert_eq!(closed.fatal_errors(), 3);

        let playback_retained = running
            .after_shutdown(HeadlessEnduranceShutdownProjection {
                playback_owner_consumed: false,
                preview_closed: true,
                audio_closed: true,
                app_residual_owners_closed: true,
                app_background: Some(AppBackgroundEnduranceSnapshot::default()),
                gpu_closed: true,
                gpu_device_losses: 2,
                gpu_fatal_errors: 1,
                transport_shutdown_failed: false,
            })
            .expect("retained terminal projection");
        assert_eq!(playback_retained.playback_pending, 1);
        assert_eq!(playback_retained.other_queue_depth, 4);
        assert_eq!(playback_retained.owned_resource_units, 9);
        assert_eq!(playback_retained.fatal_errors(), 4);

        let incomplete = running
            .after_shutdown(HeadlessEnduranceShutdownProjection {
                playback_owner_consumed: true,
                preview_closed: false,
                audio_closed: true,
                app_residual_owners_closed: false,
                app_background: Some(AppBackgroundEnduranceSnapshot::default()),
                gpu_closed: false,
                gpu_device_losses: 4,
                gpu_fatal_errors: 2,
                transport_shutdown_failed: true,
            })
            .expect("incomplete terminal projection");
        assert_eq!(incomplete.playback_pending, 1);
        assert_eq!(incomplete.other_queue_depth, 4);
        assert_eq!(incomplete.owned_resource_units, 9);
        assert_eq!(incomplete.gpu_device_losses, 4);
        assert_eq!(incomplete.fatal_errors(), 8);
    }

    #[test]
    fn failed_terminal_projection_preserves_running_counters_and_fails_closed() {
        let running_background = AppBackgroundEnduranceSnapshot {
            media_import: AppBackgroundDomainSnapshot {
                queue_depth: 5,
                owned_resource_units: 6,
                cumulative_failures: 7,
                worker_health_failures: 8,
            },
            ..AppBackgroundEnduranceSnapshot::default()
        };
        let running = HeadlessEnduranceOwnerSnapshot {
            playback_pending: 0,
            other_queue_depth: 4,
            owned_resource_units: 9,
            gpu_device_losses: 2,
            gpu_fatal_errors: 1,
            other_fatal_errors: 2,
            app_background: running_background,
            fatal_error_total: 18,
            owner_capture_failed: false,
        };

        let failed = running.fail_closed_after_shutdown(HeadlessEnduranceShutdownProjection {
            playback_owner_consumed: true,
            preview_closed: true,
            audio_closed: true,
            app_residual_owners_closed: true,
            app_background: None,
            gpu_closed: true,
            gpu_device_losses: 3,
            gpu_fatal_errors: 1,
            transport_shutdown_failed: false,
        });

        assert_eq!(failed.playback_pending, 1);
        assert_eq!(failed.other_queue_depth, 4);
        assert_eq!(failed.owned_resource_units, 9);
        assert_eq!(failed.gpu_device_losses, 3);
        assert_eq!(failed.app_background, running_background);
        assert_eq!(failed.fatal_error_total, 19);
    }

    #[test]
    fn failed_terminal_projection_saturates_when_exact_projection_overflows() {
        let running_background = AppBackgroundEnduranceSnapshot {
            audio_idle_warmup: AppBackgroundDomainSnapshot {
                cumulative_failures: u64::MAX,
                ..AppBackgroundDomainSnapshot::default()
            },
            media_import: AppBackgroundDomainSnapshot {
                worker_health_failures: 1,
                ..AppBackgroundDomainSnapshot::default()
            },
            ..AppBackgroundEnduranceSnapshot::default()
        };
        let running = HeadlessEnduranceOwnerSnapshot {
            playback_pending: 0,
            other_queue_depth: 0,
            owned_resource_units: 0,
            gpu_device_losses: 0,
            gpu_fatal_errors: 0,
            other_fatal_errors: 0,
            app_background: running_background,
            fatal_error_total: u64::MAX,
            owner_capture_failed: false,
        };
        let projection = HeadlessEnduranceShutdownProjection {
            playback_owner_consumed: true,
            preview_closed: true,
            audio_closed: true,
            app_residual_owners_closed: true,
            app_background: Some(AppBackgroundEnduranceSnapshot::default()),
            gpu_closed: true,
            gpu_device_losses: 0,
            gpu_fatal_errors: 0,
            transport_shutdown_failed: false,
        };

        assert!(running.after_shutdown(projection).is_err());
        let failed = running.fail_closed_after_shutdown(projection);
        assert_eq!(failed.playback_pending, 1);
        assert_eq!(failed.other_queue_depth, 1);
        assert_eq!(failed.owned_resource_units, 1);
        assert_eq!(failed.fatal_error_total, u64::MAX);
        assert_eq!(failed.app_background, running_background);
    }

    #[test]
    fn owner_projection_counts_worker_backlog_pins_and_monotonic_failures() {
        let mut preview = crate::app::preview_runtime::PreviewDiagnostics::default();
        preview.scheduler.pending_requests = 1;
        preview.worker_queue.queued_jobs = 2;
        preview.worker_queue.in_flight_jobs = 3;
        preview.frame_store.media_aggregate_entries = 4;
        preview.frame_store.media_aggregate_resource_units = 5;
        preview.frame_store.viewer_entries = 6;
        preview.frame_store.pinned_viewer_bytes = 1;
        preview.visual_program_cache.entries = 7;
        preview.worker_disconnected_drops = 8;

        let mut audio = mondrian_media::AudioPlaybackSnapshot::execution_unavailable();
        audio.in_flight = 9;
        audio.render_substitution_count = 1;
        audio.render_generation_recovery_count = 2;
        audio.underrun_recovery_count = 3;
        audio.output_lifecycle.backend_loss_count = 4;
        audio.output_lifecycle.deactivation_failed_count = 5;

        let projected = project_headless_endurance_owner_snapshot(
            preview,
            HeadlessViewerGpuEnduranceSnapshot::test_fixture(1, 2, 3, 4, 5),
            audio,
            true,
            AppBackgroundEnduranceSnapshot::default(),
        )
        .expect("valid owner projection");

        assert_eq!(projected.playback_pending(), 1);
        assert_eq!(projected.other_queue_depth(), 15);
        assert_eq!(projected.owned_resource_units(), 38);
        assert_eq!(projected.gpu_device_losses(), 4);
        assert_eq!(projected.fatal_errors(), 29);
    }

    #[test]
    fn owner_projection_counts_unpolled_dependency_worker_failure() {
        let project = |preview| {
            project_headless_endurance_owner_snapshot(
                preview,
                HeadlessViewerGpuEnduranceSnapshot::test_fixture(0, 0, 0, 0, 0),
                mondrian_media::AudioPlaybackSnapshot::execution_unavailable(),
                false,
                AppBackgroundEnduranceSnapshot::default(),
            )
            .expect("valid owner projection")
        };
        let healthy = crate::app::preview_runtime::PreviewDiagnostics::default();
        let failed = crate::app::preview_runtime::PreviewDiagnostics {
            visual_dependency_health_failed: true,
            ..healthy
        };
        assert_eq!(
            project(failed).fatal_errors(),
            project(healthy).fatal_errors() + 1
        );
    }

    #[test]
    fn owner_projection_counts_callback_work_resources_and_unpolled_failure() {
        let project = |preview| {
            project_headless_endurance_owner_snapshot(
                preview,
                HeadlessViewerGpuEnduranceSnapshot::test_fixture(0, 0, 0, 0, 0),
                mondrian_media::AudioPlaybackSnapshot::execution_unavailable(),
                false,
                AppBackgroundEnduranceSnapshot::default(),
            )
            .expect("valid callback projection")
        };
        let healthy = crate::app::preview_runtime::PreviewDiagnostics::default();
        let mut failed = healthy;
        failed.work_callbacks.registrations_retained = 2;
        failed.work_callbacks.retirements_active = 1;
        failed.work_callbacks.registrations_abandoned = 1;
        failed.work_callbacks.invocations_in_flight = 3;
        failed.work_callbacks.invocation_panics = 1;
        let baseline = project(healthy);
        let failure = project(failed);
        assert_eq!(failure.fatal_errors(), baseline.fatal_errors() + 1);
        assert_eq!(
            failure.owned_resource_units(),
            baseline.owned_resource_units() + 4
        );
        assert_eq!(
            failure.other_queue_depth(),
            baseline.other_queue_depth() + 4
        );
    }
}
