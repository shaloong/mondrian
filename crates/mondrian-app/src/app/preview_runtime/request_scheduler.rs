//! Preview prefetch, preroll, adaptive-hint, and Broker-admission Adapter.

use super::*;
use crate::app::preview_access_mode::{MediaPreviewRequestIntent, PreviewMediaWorkPolicy};
use crate::app::preview_timeline_execution::{
    collect_preview_timeline_picture_demands_with_programs, resolve_preview_picture_media_demands,
    PreviewGrainGraphBinding,
};
use mondrian_media::PreviewPlaybackDirection;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// The Window may start one preparation or return to the existing CPU owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpuLookahead {
    Prefer(usize),
    Retain(usize),
    /// A fresh slow job would be revoked on the natural stop.
    WaitForEnd,
}

impl CpuLookahead {
    pub(crate) fn offset(self) -> usize {
        match self {
            Self::Prefer(offset) | Self::Retain(offset) => offset,
            Self::WaitForEnd => 0,
        }
    }
}

/// Identity of one working frame, without retaining its resources.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CpuPlaybackTarget {
    generation: u64,
    intent: PreviewPlaybackIntent,
    sequence: SequenceId,
    size: (u32, u32),
}

impl CpuPlaybackTarget {
    fn from_attempt(
        attempt: &crate::app::preview_cpu_fallback_task::PreviewCpuFallbackAttempt,
    ) -> Self {
        let key = &attempt.semantic_key;
        Self {
            generation: attempt.generation,
            intent: attempt.intent,
            sequence: key.sequence_id,
            size: (key.width, key.height),
        }
    }

    fn same_playback(self, other: Self) -> bool {
        self.sequence == other.sequence && self.intent.epoch == other.intent.epoch
    }

    fn same_run(self, other: Self) -> bool {
        self.same_playback(other)
            && self.generation == other.generation
            && self.intent.quality_revision == other.intent.quality_revision
            && self.size == other.size
    }

    fn nearby(self, other: Self) -> bool {
        self.intent.frame.abs_diff(other.intent.frame) <= CpuPlaybackCost::MAX_SAMPLE_GAP
    }
}

#[derive(Clone, Copy)]
enum CpuDemandExpiry {
    // No working frame has completed in this playback yet.
    First,
    // A more recent demand can confirm the working path during recovery.
    Recovery(CpuPlaybackTarget),
}

/// Cost of two recent, distinct working frames in a single playback run.
/// An initial deadline can contribute only a lower bound.
/// This hint cannot confer readiness or extend a demand's lifetime.
#[derive(Clone, Copy)]
pub(super) struct CpuPlaybackCost {
    measured: CpuPlaybackTarget,
    expiry: Option<CpuDemandExpiry>,
    previous_us: u64,
    last_us: u64,
}

impl CpuPlaybackCost {
    const MAX_LEAD: usize = 6;
    // A single slow decode or worker restart can span multiple target
    // advances. Age only the estimate, never a ticket or a running job.
    const MAX_SAMPLE_GAP: u64 = 3 * Self::MAX_LEAD as u64;

    // Even the faster sample needs time for admission and presentation.
    fn faster_with_margin(self, period_us: u64) -> u64 {
        self.previous_us.min(self.last_us).saturating_add(period_us / 2)
    }

    fn missed_first(self) -> bool {
        matches!(self.expiry, Some(CpuDemandExpiry::First))
    }

    fn offset(self, frame: i64, period_us: u64) -> Option<usize> {
        let delta = frame.saturating_sub(self.measured.intent.frame);
        // Without a first picture the advancing clock can keep displacing
        // cold work before any job completes. The elapsed lower bound can
        // exceed the usual lead. The media horizon still caps the target.
        if self.missed_first() {
            if period_us == 0
                || !(0..=Self::MAX_SAMPLE_GAP as i64).contains(&delta)
                || self.last_us <= period_us.saturating_mul(2)
            {
                return None;
            }
            let lead = self.last_us.div_ceil(period_us);
            return Some(lead.clamp(WINDOW_CPU_LOOKAHEAD as u64, Self::MAX_LEAD as u64) as usize);
        }
        // A ticketless result may finish while its target is still ahead.
        if !(-(Self::MAX_LEAD as i64)..=Self::MAX_SAMPLE_GAP as i64).contains(&delta)
            || period_us == 0
            || self.previous_us.min(self.last_us) <= period_us
        {
            return None;
        }
        // Leave half a period for admission, GPU continuation and presentation.
        let cost = self.previous_us.max(self.last_us).saturating_add(period_us / 2);
        let normal = cost.div_ceil(period_us).clamp(2, WINDOW_CPU_LOOKAHEAD as u64);
        // Go farther only if both recent completions require it.
        let faster = self.faster_with_margin(period_us);
        let confirmed = faster.div_ceil(period_us).min(Self::MAX_LEAD as u64);
        Some(normal.max(confirmed) as usize)
    }
}

impl<O: Clone> PreviewProductionRuntime<O> {
    // One CPU execution slot, two distinct destinations. A speculative
    // raster can serve a later demand only through the reusable frame store.
    // A single-use raster belongs to the original presentation candidate.
    pub(super) fn paces_cpu_output(&self, target: PreviewCpuOutputTarget, reusable: bool) -> bool {
        if self.viewer_cpu_fallback_active.get() {
            target == PreviewCpuOutputTarget::Raster && reusable
        } else {
            target == PreviewCpuOutputTarget::WorkingGpu
        }
    }

    pub(super) fn awaiting_first_cpu_successor(
        &self,
        attempt: &crate::app::preview_cpu_fallback_task::PreviewCpuFallbackAttempt,
    ) -> bool {
        self.cpu_playback_cost.get().is_some_and(|cost| {
            cost.previous_us == 0
                && !cost.missed_first()
                && cost.measured.same_run(CpuPlaybackTarget::from_attempt(attempt))
                && cost.measured.intent.frame.checked_add(1) == Some(attempt.intent.frame)
        })
    }

    pub(super) fn observe_cpu_playback_cost(
        &self,
        attempt: &crate::app::preview_cpu_fallback_task::PreviewCpuFallbackAttempt,
        last_us: u64,
    ) {
        if !self.paces_cpu_output(attempt.target, attempt.reusable) {
            return;
        }
        let measured = CpuPlaybackTarget::from_attempt(attempt);
        let previous_us = self
            .cpu_playback_cost
            .get()
            .filter(|old| {
                old.measured.same_run(measured)
                    && old.measured.nearby(measured)
                    && measured.intent.frame > old.measured.intent.frame
            })
            .map_or(0, |old| old.last_us);
        self.cpu_playback_cost.set(Some(CpuPlaybackCost {
            measured,
            expiry: None,
            previous_us,
            last_us,
        }));
    }

    pub(super) fn observe_cpu_demand_expiry(
        &self,
        attempt: &crate::app::preview_cpu_fallback_task::PreviewCpuFallbackAttempt,
        elapsed_us: u64,
    ) {
        if attempt.speculative || !self.paces_cpu_output(attempt.target, attempt.reusable) {
            return;
        }
        let expired = CpuPlaybackTarget::from_attempt(attempt);
        let Some(mut cost) =
            self.cpu_playback_cost.get().filter(|old| old.measured.same_playback(expired))
        else {
            self.cpu_playback_cost.set(Some(CpuPlaybackCost {
                measured: expired,
                previous_us: 0,
                last_us: elapsed_us,
                expiry: Some(CpuDemandExpiry::First),
            }));
            return;
        };
        if cost.missed_first() {
            return;
        }
        if expired.same_run(cost.measured)
            || expired.intent.quality_revision > cost.measured.intent.quality_revision
        {
            cost.expiry = Some(CpuDemandExpiry::Recovery(expired));
            self.cpu_playback_cost.set(Some(cost));
        }
    }

    /// Choose at most one coordinate in the Window's existing staging horizon.
    /// Zero and one leave the existing current and successor paths in charge.
    pub(crate) fn window_cpu_lookahead(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> Option<CpuLookahead> {
        self.cpu_lookahead_for_output(snapshot, None)
    }

    fn cpu_lookahead_for_output(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        output: Option<&PreviewOutputKey>,
    ) -> Option<CpuLookahead> {
        let cost = self.cpu_playback_cost.get()?;
        let transport = snapshot.transport();
        let current = transport.current_frame();
        let priming = output.is_none() && transport.priming_forward();
        let recovering = transport.recovering_forward();
        let steady = if priming || recovering {
            None
        } else {
            let period = app_duration_us(transport.steady_frame_period()?);
            cost.offset(current, period).map(|distance| (period, distance))
        };
        // A display raster is collected on the next window turn. Even a fast
        // worker can miss every demand when drawing takes longer than a frame.
        // Use the engine's recovery state, or a gap in current work, to warm
        // one reusable frame. Never infer delivery from worker timing.
        let raster_recovery = self.viewer_cpu_fallback_active.get()
            && (recovering
                || (transport.demand().is_some()
                    && current.saturating_sub(cost.measured.intent.frame)
                        >= WINDOW_CPU_LOOKAHEAD as i64));
        if !priming && !recovering && !raster_recovery && steady.is_none() {
            return None;
        }
        let authoring = snapshot.authoring()?;
        let sequence = authoring.active_sequence()?;
        let target = CpuPlaybackTarget {
            generation: self.execution.borrow().generation(),
            intent: transport.playback_intent(),
            sequence: sequence.id,
            size: preview_dimensions_for_snapshot(
                snapshot,
                sequence,
                self.raster_requirement.get(),
            ),
        };
        if output.is_some_and(|key| {
            key.sequence_id != target.sequence || (key.width, key.height) != target.size
        }) {
            return None;
        }
        let span = usize::try_from(authoring.last_content_frame()?.checked_sub(current)?).ok()?;
        if priming {
            // The optional second successor has three frame periods before
            // the advancing clock passes it. If neither recent job would fit,
            // collect the completed successor and let steady playback choose
            // the next coordinate. Do not defer a current or successor start.
            let period = app_duration_us(transport.frame_period()?);
            if period == 0
                || span <= WINDOW_CPU_LOOKAHEAD
                || cost.faster_with_margin(period) <= period.saturating_mul(3)
            {
                return None;
            }
            let (offset, owner, completed) = self.pending_cpu_target(target, 1)?;
            return (offset == 1 && completed && owner == cost.measured)
                .then_some(CpuLookahead::Prefer(1));
        }
        if raster_recovery
            && target.same_playback(cost.measured)
            && (steady.is_none() || !target.same_run(cost.measured))
        {
            let lead = WINDOW_CPU_LOOKAHEAD;
            if let Some((offset, _, _)) = self.pending_cpu_target(target, span.min(lead)) {
                return Some(CpuLookahead::Retain(offset));
            }
            return (output.is_none() && span > lead).then_some(CpuLookahead::Prefer(lead));
        }
        let Some((period_us, distance)) = steady else {
            return self.recovering_cpu_lookahead(target, cost, span);
        };
        if !target.same_run(cost.measured) {
            return None;
        }
        // Expand only within the existing media prefetch horizon. The
        // Window substitutes its farthest candidate without adding a slot.
        let horizon = media_preview_forward_prefetch_window_frames(sequence.settings.frame_rate)
            .unwrap_or(WINDOW_CPU_LOOKAHEAD)
            .clamp(WINDOW_CPU_LOOKAHEAD, CpuPlaybackCost::MAX_LEAD);
        let distance = distance.min(horizon);
        if let Some((offset, _, completed)) = self.pending_cpu_target(target, span.min(horizon))
            // A terminal delivery may leave a completed speculative attempt
            // in the slot until the next tick. It no longer needs this turn.
            && (offset != 0 || transport.demand().is_some() || !completed)
        {
            return Some(CpuLookahead::Retain(offset));
        }
        if cost.missed_first() && span <= distance {
            return None;
        }
        // The natural stop retires playback work. Avoid starting a new
        // attempt that neither of the last two jobs could have completed
        // before that boundary. Existing work and the final still keep
        // their normal admission and cancellation rules.
        let faster = cost.previous_us.min(cost.last_us);
        if faster > period_us.saturating_mul(2) {
            let remaining_us = (span as u64).saturating_mul(period_us);
            if remaining_us < cost.faster_with_margin(period_us) {
                return Some(CpuLookahead::WaitForEnd);
            }
            // Leave the final still to its own demand after the clock stops.
            if distance >= span {
                return Some(CpuLookahead::Prefer(span.saturating_sub(1)));
            }
        }
        (span >= 2).then_some(CpuLookahead::Prefer(distance.min(span)))
    }

    /// The Window may move the exact, completed successor into ordinary
    /// ticketless staging while the current demand is still loading.
    pub(crate) fn can_stage_completed_successor(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> bool {
        self.window_cpu_lookahead(snapshot) == Some(CpuLookahead::Retain(1))
            && self
                .cpu_fallback_in_flight
                .borrow()
                .as_ref()
                .is_some_and(|owner| owner.completion.is_some())
    }

    fn pending_cpu_target(
        &self,
        current: CpuPlaybackTarget,
        limit: usize,
    ) -> Option<(usize, CpuPlaybackTarget, bool)> {
        let pending = self.cpu_fallback_in_flight.borrow();
        let owner = pending.as_ref()?;
        if owner.deferred_stop.is_some()
            || !owner.attempt.speculative
            || !self.paces_cpu_output(owner.attempt.target, owner.attempt.reusable)
        {
            return None;
        }
        let target = CpuPlaybackTarget::from_attempt(&owner.attempt);
        let offset =
            usize::try_from(target.intent.frame.checked_sub(current.intent.frame)?).ok()?;
        (target.same_run(current) && offset <= limit).then_some((
            offset,
            target,
            owner.completion.is_some(),
        ))
    }

    /// A quality change replaces the generation. The prior working frame
    /// can age out before the first new picture, and a later deadline can
    /// interrupt recovery again. Only a recent expiry in this exact run
    /// confirms the path independently of the previous timing sample.
    fn recovering_cpu_lookahead(
        &self,
        current: CpuPlaybackTarget,
        cost: CpuPlaybackCost,
        span: usize,
    ) -> Option<CpuLookahead> {
        let measured = cost.measured;
        let recent_expiry = match cost.expiry {
            Some(CpuDemandExpiry::First) => return None,
            Some(CpuDemandExpiry::Recovery(expired)) => {
                current.same_run(expired) && current.nearby(expired)
            }
            None => false,
        };
        if !current.same_playback(measured) || (!current.nearby(measured) && !recent_expiry) {
            return None;
        }
        let lead = WINDOW_CPU_LOOKAHEAD;
        let pending = self.pending_cpu_target(current, lead.min(span));
        if recent_expiry || current.intent.quality_revision > measured.intent.quality_revision {
            if let Some((offset, _, _)) = pending {
                return Some(CpuLookahead::Retain(offset));
            }
            // A preference alone cannot block a current demand. Leave the
            // terminal still to its own demand after the clock stops.
            return (span > lead).then_some(CpuLookahead::Prefer(lead));
        }
        // The first success updates the measurement before the Window
        // collects the frame. Protect only that exact completed owner.
        let (offset, owner, completed) = pending?;
        (offset > 0 && completed && owner == measured).then_some(CpuLookahead::Retain(offset))
    }

    /// Admission applies only after exact hits and matching owners have been served.
    pub(super) fn defer_window_cpu_start(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        key: &PreviewOutputKey,
    ) -> bool {
        if !snapshot.protects_cpu_lookahead() {
            return false;
        }
        let Some(hint) = self.cpu_lookahead_for_output(snapshot, Some(key)) else {
            return false;
        };
        if matches!(hint, CpuLookahead::Retain(1..) | CpuLookahead::WaitForEnd) {
            return true;
        }
        // Do not let a fresh current job displace near-future work
        // after both recent jobs took more than two frame periods.
        let transport = snapshot.transport();
        let (Some(period), Some(cost)) = (
            transport.steady_frame_period(),
            self.cpu_playback_cost.get(),
        ) else {
            return false;
        };
        // A newly started, slower-than-two-frames successor cannot
        // arrive in the gap before a frame we have already computed.
        let backfill = transport.is_successor_preparation()
            && transport.current_frame() < cost.measured.intent.frame;
        (!transport.is_speculative_preparation() || backfill)
            && cost.previous_us.min(cost.last_us) > app_duration_us(period).saturating_mul(2)
    }
}

const MEDIA_PREVIEW_COLD_ACTIVATION_LOOKAHEAD_US: u64 = 2_000_000;
const MEDIA_PREVIEW_COLD_ACTIVATION_MAX_FRAMES: i64 = 120;
// Retain the complete 250 ms prefix at the canonical 24 fps qualification
// rate. Four future frames allowed a real PlaybackCursor decode admitted at
// startup to finish only after frame six had become current, forcing the Audio
// clock to skip otherwise-ready presentation coordinates. Six is the temporal
// ceiling; aggregate frame planning reduces the accepted near prefix whenever
// current plus the complete (possibly multi-layer) cold activation would
// exceed the Standard eight-unit physical grant.
const MEDIA_PREVIEW_PREROLL_MEDIA_FRAMES: usize = 6;
const FUTURE_MEDIA_WINDOW_CACHE_CAPACITY: usize =
    MEDIA_PREVIEW_COLD_ACTIVATION_MAX_FRAMES as usize + 2;
const FUTURE_MEDIA_WINDOW_MAX_REUSES_PER_FRAME: u8 = 32;

const fn opposite_media_preview_worker_lane(
    lane: MediaPreviewWorkerLane,
) -> MediaPreviewWorkerLane {
    match lane {
        MediaPreviewWorkerLane::Playback => MediaPreviewWorkerLane::NonPlayback,
        MediaPreviewWorkerLane::NonPlayback
        | MediaPreviewWorkerLane::Still
        | MediaPreviewWorkerLane::Any => MediaPreviewWorkerLane::Playback,
    }
}

/// A paused picture and its temporal taps share one demand. Assign at most one
/// moving source to each still-capable worker for that demand. This is only a
/// placement hint for new jobs. No decoded resources or leases live here.
#[derive(Default)]
pub(super) struct StillDemandAffinity {
    demand: Option<mondrian_playback::MediaWorkDemandId>,
    sources: [Option<mondrian_media::PreviewDecodeSource>; 2],
}

impl StillDemandAffinity {
    pub(super) fn lane(
        &mut self,
        demand: mondrian_playback::MediaWorkDemandId,
        source: &mondrian_media::PreviewDecodeSource,
        worker_count: usize,
    ) -> Option<MediaPreviewWorkerLane> {
        use MediaPreviewWorkerLane::{NonPlayback, Still};
        // Without a dedicated Still worker there is only one eligible lane.
        if source.is_still_image()
            || !(0..worker_count)
                .any(|index| media_preview_worker_lane(index, worker_count) == Still)
        {
            return None;
        }
        if self.demand != Some(demand) {
            self.demand = Some(demand);
            self.sources = [None, None];
        }
        for (slot, lane) in self.sources.iter_mut().zip([Still, NonPlayback]) {
            let assigned = slot.get_or_insert_with(|| source.clone());
            if assigned == source {
                return Some(lane);
            }
        }
        // Further sources can use whichever worker becomes available first.
        None
    }
}

/// Exhaustive result of one App media-request admission attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MediaPreviewRequestAdmission {
    /// A new Broker payload and its physical work lease were admitted.
    Scheduled,
    /// Compatible queued or in-flight work already owns the request.
    ExistingWork,
    /// The physical frame became resident before work admission.
    AlreadyResident,
    /// Decoder-session residency is changing transport family.
    DeferredResidencyTransition,
    /// Aggregate physical media ownership is temporarily full.
    DeferredAggregateCapacity,
    /// Scheduler or realtime execution pressure deferred work.
    DeferredExecutionPressure,
    /// The fixed Priming horizon ended before speculative work could own a producer.
    ExpiredPrerollDeadline,
    /// The exact current Viewer closure exceeds its machine-class grant.
    BlockedCurrentDemand,
    /// Aggregate ownership is full without a producer that can publish retry.
    BlockedAggregateCapacity,
    /// The physical media source lacks immutable reuse identity.
    InvalidMediaIdentity,
    /// The request priority/access pair violated the scheduler contract.
    InvalidScheduling,
    /// The execution generation was superseded before Broker admission.
    ObsoleteGeneration,
    /// No media worker can accept the request.
    WorkerUnavailable,
}

impl MediaPreviewRequestAdmission {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::ExistingWork => "existing_work",
            Self::AlreadyResident => "already_resident",
            Self::DeferredResidencyTransition => "deferred_residency_transition",
            Self::DeferredAggregateCapacity => "deferred_aggregate_capacity",
            Self::DeferredExecutionPressure => "deferred_execution_pressure",
            Self::ExpiredPrerollDeadline => "expired_preroll_deadline",
            Self::BlockedCurrentDemand => "blocked_current_demand",
            Self::BlockedAggregateCapacity => "blocked_aggregate_capacity",
            Self::InvalidMediaIdentity => "invalid_media_identity",
            Self::InvalidScheduling => "invalid_scheduling",
            Self::ObsoleteGeneration => "obsolete_generation",
            Self::WorkerUnavailable => "worker_unavailable",
        }
    }
}

pub(super) fn aggregate_pressure_has_observable_retry_owner(
    preemption_requested: bool,
    scheduler: MediaPreviewSchedulerDiagnostics,
    queue: MediaPreviewJobQueueDiagnostics,
) -> bool {
    preemption_requested
        || scheduler.pending_requests > 0
        || queue.queued_jobs > 0
        || queue.in_flight_jobs > 0
        || queue.in_flight_completed_jobs > 0
}

enum MediaWorkReservationOutcome {
    Reserved(mondrian_playback::MediaWorkResourceLease),
    AlreadyResident,
    DeferredAggregatePressure,
    BlockedCurrentDemand,
    BlockedAggregateCapacity,
    InvalidMediaIdentity,
}

#[derive(Clone)]
struct PlannedMediaRequest {
    key: MediaPreviewKey,
    reservation: MediaPreviewResidencyReservation,
    hardware_decode_request: PreviewHardwareDecodeRequest,
    hardware_decode_device_selector: Option<HwAccelDeviceSelector>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FutureMediaWindowIdentity {
    authoring_session_id: AuthoringSessionId,
    author_generation: u64,
    root_sequence_id: SequenceId,
    root_sequence_revision: mondrian_core::SequenceRevision,
    effect_registry_revision: u64,
    runtime_scale: mondrian_playback::PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
    target_resolution: Resolution,
    color_context: ProgramColorContext,
    asset_library_revision: u64,
    grain_calibration_revision: u64,
    proxy_config: mondrian_media::ProxyConfig,
    hardware_admission: Option<PlaybackHardwareDecodeAdmission>,
    viewer_cpu_fallback: bool,
}

#[derive(Clone)]
enum CachedFutureMediaFrame {
    Complete(Arc<[PlannedMediaRequest]>),
    Unavailable,
}

#[derive(Clone)]
struct CachedFutureMediaFrameEntry {
    frame: i64,
    plan: CachedFutureMediaFrame,
    reuse_count: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FutureMediaColdActivationMemo {
    observed_from_frame: i64,
    activation_frame: Option<i64>,
}

struct FutureMediaColdActivationResidency {
    activation_frame: i64,
    frames: Vec<FutureMediaResidentFrame>,
    preparation_guards: Vec<(MediaPreviewKey, MediaPreviewFrame)>,
    source_coverage_guards: Vec<FutureMediaResidentFrame>,
    cursor_coverage_guards: Vec<FutureMediaResidentFrame>,
    preparation_work_keys: Vec<MediaPreviewKey>,
}

struct FutureMediaResidentFrame {
    key: MediaPreviewKey,
    /// Last accepted forward Timeline coordinate using this physical sample.
    through_frame: i64,
    _frame: MediaPreviewFrame,
}

#[derive(Clone, Copy)]
enum FutureMediaPrefixScope<'a> {
    CompleteFrames,
    FirstMissingFrame,
    SourceCoverage(&'a [mondrian_media::PreviewDecodeSource]),
}

#[derive(Default)]
struct FutureMediaSourceObservationMemo {
    by_path: HashMap<PathBuf, mondrian_media::MediaFileFingerprint>,
}

impl FutureMediaSourceObservationMemo {
    fn observe(&mut self, path: &std::path::Path) -> mondrian_media::MediaFileFingerprint {
        *self
            .by_path
            .entry(path.to_path_buf())
            .or_insert_with(|| mondrian_media::MediaFileFingerprint::capture(path))
    }

    fn observation_count(&self) -> usize {
        self.by_path.len()
    }
}

/// Small process-local cache for immutable future-frame media contracts.
///
/// Immutable lowering entries deliberately retain neither Frame Store
/// observations nor Broker, failure-memory, resource-headroom, or
/// proxy-generation state. Those facts are sampled again for every planning
/// attempt. One separately identified cold-activation dependency closure may
/// retain Frame Store leases until playback reaches that activation or the
/// complete window identity changes. This bounded owner prevents ordinary
/// rolling prefetch from evicting a decoder session that Priming already
/// proved ready.
pub(super) struct FutureMediaWindowCache {
    identity: Option<FutureMediaWindowIdentity>,
    frames: VecDeque<CachedFutureMediaFrameEntry>,
    cold_activation: Option<FutureMediaColdActivationMemo>,
    cold_activation_residency: Option<FutureMediaColdActivationResidency>,
    playback_source_worker_affinity:
        HashMap<mondrian_media::PreviewDecodeSource, MediaPreviewWorkerLane>,
    playback_source_worker_recency: VecDeque<mondrian_media::PreviewDecodeSource>,
    next_playback_source_lane: MediaPreviewWorkerLane,
    cache_hits: u64,
    semantic_frame_evaluations: u64,
    media_request_lowerings: u64,
    identity_invalidations: u64,
    source_fingerprint_observations: u64,
}

impl Default for FutureMediaWindowCache {
    fn default() -> Self {
        Self {
            identity: None,
            frames: VecDeque::with_capacity(FUTURE_MEDIA_WINDOW_CACHE_CAPACITY),
            cold_activation: None,
            cold_activation_residency: None,
            playback_source_worker_affinity: HashMap::new(),
            playback_source_worker_recency: VecDeque::new(),
            next_playback_source_lane: MediaPreviewWorkerLane::NonPlayback,
            cache_hits: 0,
            semantic_frame_evaluations: 0,
            media_request_lowerings: 0,
            identity_invalidations: 0,
            source_fingerprint_observations: 0,
        }
    }
}

impl FutureMediaWindowCache {
    fn activate(&mut self, identity: FutureMediaWindowIdentity) {
        if self.identity.as_ref() == Some(&identity) {
            return;
        }
        self.clear_lowering_plans();
        self.identity = Some(identity);
    }

    fn get(
        &mut self,
        identity: FutureMediaWindowIdentity,
        frame: i64,
    ) -> Option<CachedFutureMediaFrame> {
        self.activate(identity);
        let position = self.frames.iter().position(|entry| entry.frame == frame)?;
        let mut entry = self.frames.remove(position)?;
        if entry.reuse_count >= FUTURE_MEDIA_WINDOW_MAX_REUSES_PER_FRAME {
            return None;
        }
        entry.reuse_count = entry.reuse_count.saturating_add(1);
        let plan = entry.plan.clone();
        self.frames.push_back(entry);
        Some(plan)
    }

    fn insert(
        &mut self,
        identity: FutureMediaWindowIdentity,
        frame: i64,
        plan: CachedFutureMediaFrame,
    ) {
        self.activate(identity);
        if let Some(position) = self.frames.iter().position(|entry| entry.frame == frame) {
            self.frames.remove(position);
        }
        while self.frames.len() >= FUTURE_MEDIA_WINDOW_CACHE_CAPACITY {
            self.frames.pop_front();
        }
        self.frames
            .push_back(CachedFutureMediaFrameEntry { frame, plan, reuse_count: 0 });
    }

    fn remove(&mut self, frame: i64) {
        if let Some(position) = self.frames.iter().position(|entry| entry.frame == frame) {
            self.frames.remove(position);
        }
    }

    pub(super) fn cold_activation(
        &mut self,
        current_frame: i64,
        horizon_frame: i64,
    ) -> Option<Option<i64>> {
        let memo = self.cold_activation?;
        if let Some(residency) = self.cold_activation_residency.as_mut() {
            // A prepared restart has moved the decoder cursor. Keep every
            // still-needed old sample, including repeated uses at unlike
            // source/Timeline cadences, but release coverage already consumed
            // by the authoritative current coordinate. GPU submissions retain
            // their own input leases until actual completion.
            residency
                .cursor_coverage_guards
                .retain(|guard| guard.through_frame >= current_frame);
        }
        match memo.activation_frame {
            // Once the distinct source owns its exact residency, crossing the
            // ordinary prefetch-window edge must not turn that one activation
            // into a sliding frame-by-frame cold target. Retain it until
            // playback reaches the frame, the horizon no longer contains it,
            // or the complete semantic identity rotates.
            Some(frame) if current_frame < frame && frame <= horizon_frame => Some(Some(frame)),
            None if memo.observed_from_frame == current_frame => Some(None),
            Some(_) | None => {
                self.cold_activation = None;
                self.cold_activation_residency = None;
                None
            }
        }
    }

    fn remember_cold_activation(
        &mut self,
        observed_from_frame: i64,
        activation_frame: Option<i64>,
    ) {
        if self.cold_activation.and_then(|memo| memo.activation_frame) != activation_frame {
            self.cold_activation_residency = None;
        }
        self.cold_activation =
            Some(FutureMediaColdActivationMemo { observed_from_frame, activation_frame });
    }

    fn retain_cold_activation_residency(
        &mut self,
        activation_frame: i64,
        frames: Vec<FutureMediaResidentFrame>,
    ) {
        if frames.is_empty()
            || self.cold_activation.and_then(|memo| memo.activation_frame) != Some(activation_frame)
        {
            return;
        }
        let cursor_coverage_guards = self
            .cold_activation_residency
            .as_mut()
            .filter(|residency| residency.activation_frame == activation_frame)
            .map(|residency| std::mem::take(&mut residency.cursor_coverage_guards))
            .unwrap_or_default();
        self.cold_activation_residency = Some(FutureMediaColdActivationResidency {
            activation_frame,
            frames,
            preparation_guards: Vec::new(),
            source_coverage_guards: Vec::new(),
            cursor_coverage_guards,
            preparation_work_keys: Vec::new(),
        });
    }

    fn retain_cold_preparation(
        &mut self,
        activation_frame: i64,
        preparation_guards: Vec<(MediaPreviewKey, MediaPreviewFrame)>,
        source_coverage_guards: Vec<FutureMediaResidentFrame>,
        cursor_coverage_guards: Vec<FutureMediaResidentFrame>,
        preparation_work_keys: Vec<MediaPreviewKey>,
    ) {
        if (preparation_guards.is_empty()
            && source_coverage_guards.is_empty()
            && cursor_coverage_guards.is_empty()
            && preparation_work_keys.is_empty())
            || self.cold_activation.and_then(|memo| memo.activation_frame) != Some(activation_frame)
        {
            return;
        }
        let residency = self.cold_activation_residency.get_or_insert_with(|| {
            FutureMediaColdActivationResidency {
                activation_frame,
                frames: Vec::new(),
                preparation_guards: Vec::new(),
                source_coverage_guards: Vec::new(),
                cursor_coverage_guards: Vec::new(),
                preparation_work_keys: Vec::new(),
            }
        });
        debug_assert_eq!(residency.activation_frame, activation_frame);
        residency.frames.clear();
        // An independent input can enter while an earlier cold request still
        // owns its worker. Extend that same preparation instead of replacing
        // the earlier producer's coverage or completed inputs.
        for (key, frame) in preparation_guards {
            if !residency.preparation_guards.iter().any(|(held, _)| *held == key) {
                residency.preparation_guards.push((key, frame));
            }
        }
        for key in preparation_work_keys {
            if !residency.preparation_work_keys.contains(&key) {
                residency.preparation_work_keys.push(key);
            }
        }
        residency.source_coverage_guards.extend(source_coverage_guards);
        // Unlike a different source's temporary worker occupation, this
        // cursor has already moved away from the near samples. Their guards
        // survive completion and full activation readiness until the cut.
        residency.cursor_coverage_guards.extend(cursor_coverage_guards);
        if residency.preparation_work_keys.is_empty() {
            residency.source_coverage_guards.clear();
        }
    }

    fn reconcile_cold_preparation(
        &mut self,
        active_work_keys: impl FnOnce() -> Vec<MediaPreviewKey>,
        mut resident_frame: impl FnMut(&MediaPreviewKey) -> Option<MediaPreviewFrame>,
    ) {
        let Some(residency) = self.cold_activation_residency.as_mut() else {
            return;
        };
        if residency.preparation_work_keys.is_empty() {
            return;
        }
        let active_work_keys = active_work_keys();
        residency.preparation_work_keys.retain(|key| {
            if active_work_keys.contains(key) {
                return true;
            }
            // The Broker's actual lease return ends worker coverage, including
            // canceled attempts whose publication binding is already gone. Capture a
            // successful cold input before releasing that coverage, so nearer
            // rolling admission cannot evict the newly completed source.
            if !residency.preparation_guards.iter().any(|(held, _)| held == key)
                && let Some(frame) = resident_frame(key)
            {
                residency.preparation_guards.push((key.clone(), frame));
            }
            false
        });
        if residency.preparation_work_keys.is_empty() {
            residency.source_coverage_guards.clear();
        }
    }

    /// Bind newly discovered cold sources to the worker that will open them.
    ///
    /// Playback decoder Sessions are worker-local. The first current source
    /// owns the Playback lane; a distinct activation opens on the opposite
    /// lane and all later requests for that exact physical source retain the
    /// same affinity. Existing source ownership wins for persistent layers at
    /// an edit. The recency index bounds this ownership to the same capacity
    /// as the semantic lookahead cache.
    fn assign_cold_activation_worker_affinity(&mut self, plan: &FutureMediaPrefixPlan) {
        let closure = plan.first_media_frame.as_deref().unwrap_or(&[]);
        let existing_lane = closure.iter().find_map(|request| {
            let source = request.key.decode.source();
            (!source.is_still_image())
                .then(|| self.existing_playback_worker_affinity(source))
                .flatten()
        });
        let activation_lane = existing_lane
            .map(opposite_media_preview_worker_lane)
            .unwrap_or(self.next_playback_source_lane);
        let mut assigned = false;
        for request in closure {
            let source = request.key.decode.source();
            if !source.is_still_image()
                && !self.playback_source_worker_affinity.contains_key(source)
            {
                self.remember_playback_worker_affinity(source.clone(), activation_lane);
                assigned = true;
            }
        }
        if assigned {
            self.next_playback_source_lane = opposite_media_preview_worker_lane(activation_lane);
        }
    }

    fn cold_activation_shared_near_sources(
        &self,
        cold_requests: &[PlannedMediaRequest],
        near_closure: &[PlannedMediaRequest],
        worker_count: usize,
    ) -> Vec<mondrian_media::PreviewDecodeSource> {
        near_closure
            .iter()
            .filter_map(|near| {
                let source = near.key.decode.source();
                let lane = self.playback_source_worker_affinity.get(source)?;
                (!source.is_still_image()
                    && cold_requests.iter().any(|cold| {
                        let cold_source = cold.key.decode.source();
                        !cold_source.is_still_image()
                            && cold_source != source
                            && self
                                .playback_source_worker_affinity
                                .get(cold_source)
                                .is_some_and(|cold_lane| worker_count == 1 || cold_lane == lane)
                    }))
                .then(|| source.clone())
            })
            .collect()
    }

    pub(super) fn playback_worker_affinity(
        &mut self,
        source: &mondrian_media::PreviewDecodeSource,
        worker_count: usize,
    ) -> MediaPreviewWorkerLane {
        if source.is_still_image() {
            // Use the actual bounded worker topology. Two-worker hosts have
            // no dedicated Still lane; the CPU-still slot on NonPlayback
            // preserves its separate moving-source decoder session.
            return media_preview_worker_lane(worker_count.saturating_sub(1), worker_count);
        }
        self.existing_playback_worker_affinity(source).unwrap_or_else(|| {
            // Independent moving sources can decode concurrently on the two
            // existing moving-source owners. Never place moving work on a
            // dedicated Still lane, or move an already-bound decoder Session.
            let lane = if worker_count <= 1 || self.playback_source_worker_affinity.is_empty() {
                MediaPreviewWorkerLane::Playback
            } else {
                self.next_playback_source_lane
            };
            self.remember_playback_worker_affinity(source.clone(), lane);
            self.next_playback_source_lane = opposite_media_preview_worker_lane(lane);
            lane
        })
    }

    fn existing_playback_worker_affinity(
        &mut self,
        source: &mondrian_media::PreviewDecodeSource,
    ) -> Option<MediaPreviewWorkerLane> {
        let lane = self.playback_source_worker_affinity.get(source).copied()?;
        self.touch_playback_worker_affinity(source.clone());
        Some(lane)
    }

    pub(super) fn remember_playback_worker_affinity(
        &mut self,
        source: mondrian_media::PreviewDecodeSource,
        lane: MediaPreviewWorkerLane,
    ) {
        self.playback_source_worker_affinity.insert(source.clone(), lane);
        self.touch_playback_worker_affinity(source);
        while self.playback_source_worker_recency.len() > FUTURE_MEDIA_WINDOW_CACHE_CAPACITY {
            if let Some(expired) = self.playback_source_worker_recency.pop_front() {
                self.playback_source_worker_affinity.remove(&expired);
            }
        }
    }

    fn touch_playback_worker_affinity(&mut self, source: mondrian_media::PreviewDecodeSource) {
        if let Some(index) =
            self.playback_source_worker_recency.iter().position(|known| *known == source)
        {
            self.playback_source_worker_recency.remove(index);
        }
        self.playback_source_worker_recency.push_back(source);
    }

    /// Release only payload-owning lookahead residency.
    ///
    /// Immutable lowering plans and source-to-worker ownership are not decoded
    /// frame residency. Keeping them across an in-family resource trim prevents
    /// the same physical Playback source from reopening on another worker after
    /// its Frame Store entries are reclaimed.
    pub(super) fn release_decoded_residency(&mut self) {
        self.cold_activation_residency = None;
    }

    /// Discard semantic lookahead without moving worker-local decoder ownership.
    ///
    /// Author, output, proxy, and admission changes invalidate lowered plans,
    /// but they do not by themselves destroy compatible decoder Sessions.
    pub(super) fn clear_lowering_plans(&mut self) {
        if self.identity.take().is_some()
            || !self.frames.is_empty()
            || self.cold_activation_residency.is_some()
        {
            self.identity_invalidations = self.identity_invalidations.saturating_add(1);
        }
        self.frames.clear();
        self.cold_activation = None;
        self.cold_activation_residency = None;
    }

    /// A physical Runtime/session retirement also releases source placement.
    pub(super) fn clear(&mut self) {
        self.clear_lowering_plans();
        self.playback_source_worker_affinity.clear();
        self.playback_source_worker_recency.clear();
        self.next_playback_source_lane = MediaPreviewWorkerLane::NonPlayback;
    }

    fn record_evaluation(&mut self, lowering_count: usize) {
        self.semantic_frame_evaluations = self.semantic_frame_evaluations.saturating_add(1);
        self.media_request_lowerings =
            self.media_request_lowerings.saturating_add(lowering_count as u64);
    }

    fn record_cache_hit(&mut self) {
        self.cache_hits = self.cache_hits.saturating_add(1);
    }

    fn record_source_fingerprint_observations(&mut self, observations: usize) {
        self.source_fingerprint_observations =
            self.source_fingerprint_observations.saturating_add(observations as u64);
    }

    pub(super) fn diagnostics(&self) -> PreviewFutureMediaWindowDiagnostics {
        PreviewFutureMediaWindowDiagnostics {
            cache_hits: self.cache_hits,
            semantic_frame_evaluations: self.semantic_frame_evaluations,
            media_request_lowerings: self.media_request_lowerings,
            identity_invalidations: self.identity_invalidations,
            source_fingerprint_observations: self.source_fingerprint_observations,
            retained_cold_activation_frame: self
                .cold_activation_residency
                .as_ref()
                .filter(|residency| !residency.frames.is_empty())
                .map(|residency| residency.activation_frame),
            retained_cold_activation_media_frames: self
                .cold_activation_residency
                .as_ref()
                .map_or(0, |residency| residency.frames.len()),
            retained_cold_preparation_media_frames: self.cold_activation_residency.as_ref().map_or(
                0,
                |residency| {
                    residency.preparation_guards.len()
                        + residency.source_coverage_guards.len()
                        + residency.cursor_coverage_guards.len()
                },
            ),
        }
    }
}

struct FutureMediaPrefixPlan {
    /// The first scoped frame's immutable logical source inputs, including resident
    /// and pending keys. Complete-frame plans use the full closure to derive
    /// cold Session affinity; source coverage projects only the selected owner.
    /// This Arc retains no pixel leases and proves no physical admission.
    first_media_frame: Option<Arc<[PlannedMediaRequest]>>,
    /// Physical guards that keep accepted near-term resident frames non-evictable
    /// until every planned missing request has transferred into Broker ownership.
    resident_guards: Vec<FutureMediaResidentFrame>,
    requests: Vec<PlannedMediaRequest>,
    ready_media_frames: usize,
    preservable_media_frames: usize,
    window_proven_blank: bool,
    /// The next scoped closure is unavailable or exceeds remaining request or
    /// physical grants. Farther work cannot cross that admission frontier.
    admission_limit_reached: bool,
}

impl FutureMediaPrefixPlan {
    fn retain_frontier_guards(
        &mut self,
        nearest: &[PlannedMediaRequest],
        resident_keys: &mut HashSet<MediaPreviewKey>,
    ) {
        // The closest complete picture and the candidate missing picture
        // retain their complete resident closures. Intermediate inputs on
        // another owner stay ordinary evictable Store entries. The cold
        // owner's separate source coverage will acquire its own exact guards.
        let guards = std::mem::take(&mut self.resident_guards);
        resident_keys.clear();
        for guard in guards {
            let key = &guard.key;
            let closest = self
                .first_media_frame
                .as_ref()
                .is_some_and(|requests| requests.iter().any(|request| request.key == *key));
            if closest || nearest.iter().any(|request| request.key == *key) {
                resident_keys.insert(key.clone());
                self.resident_guards.push(guard);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FutureMediaPrefetchReadiness {
    bounded_cold_activation_ready: bool,
    bounded_cold_activation_frame: Option<i64>,
}

impl FutureMediaPrefetchReadiness {
    const READY: Self = Self {
        bounded_cold_activation_ready: true,
        bounded_cold_activation_frame: None,
    };
    const PENDING: Self = Self {
        bounded_cold_activation_ready: false,
        bounded_cold_activation_frame: None,
    };
}

impl Default for FutureMediaPrefixPlan {
    fn default() -> Self {
        Self {
            first_media_frame: None,
            resident_guards: Vec::new(),
            requests: Vec::new(),
            ready_media_frames: 0,
            preservable_media_frames: 0,
            window_proven_blank: true,
            admission_limit_reached: false,
        }
    }
}

impl<O: Clone> PreviewProductionRuntime<O> {
    pub(super) fn consume_settled_aggregate_capacity_retry(&self) -> bool {
        if !self.media_aggregate_capacity_waiting.get()
            || aggregate_pressure_has_observable_retry_owner(
                false,
                self.scheduler.diagnostics(),
                self.jobs.diagnostics(),
            )
        {
            return false;
        }
        self.media_aggregate_capacity_waiting.set(false);
        true
    }

    /// Consume deferred media dependencies whose physical Broker owner has
    /// settled without leaving a usable current-candidate wakeup.
    pub(super) fn consume_settled_media_retry(&self) -> bool {
        let current_generation = self.execution.borrow().generation();
        let mut settled = false;
        let mut settled_keys = Vec::new();
        {
            self.media_existing_work_waiters.borrow_mut().retain(|key, binding| {
                if binding.generation != current_generation {
                    return false;
                }
                if self.scheduler.existing_work_binding_has_owner(key, *binding) {
                    true
                } else {
                    settled = true;
                    if !settled_keys.contains(key) {
                        settled_keys.push(key.clone());
                    }
                    false
                }
            });
        }
        let realtime_pressure_active = self.playback_realtime_work_pending();
        self.media_execution_pressure_waiters.borrow_mut().retain(|key, generation| {
            if *generation != current_generation {
                return false;
            }
            if realtime_pressure_active {
                true
            } else {
                settled = true;
                if !settled_keys.contains(key) {
                    settled_keys.push(key.clone());
                }
                false
            }
        });
        // A retained Timeline evaluation records the producer dependency that
        // justified returning Loading. If that producer settles without a
        // reusable result (cancellation, expiry, or cache-only completion),
        // the candidate retry must also remove the dependency level. Merely
        // waking the candidate leaves acquire_frame_evaluation() hitting the
        // old wait forever and prevents a replacement owner from being
        // admitted at the same exact frame.
        for key in settled_keys {
            self.invalidate_evaluations_for_media_key(&key);
        }
        if settled {
            self.media_retry_pending.set(true);
        }
        self.media_retry_pending.get()
    }

    /// Wake Window or Headless consumption when a candidate-local retry owner
    /// settles after Timeline evaluation but before Loading is returned. The
    /// waiter remains authoritative until the next poll consumes it, so the
    /// wake hint cannot become completion evidence by itself.
    pub(super) fn publish_media_retry_if_actionable(&self) {
        let current_generation = self.execution.borrow().generation();
        let existing_work_actionable =
            self.media_existing_work_waiters.borrow().iter().any(|(key, binding)| {
                binding.generation == current_generation
                    && !self.scheduler.existing_work_binding_has_owner(key, *binding)
            });
        let pressure_actionable = !self.playback_realtime_work_pending()
            && self
                .media_execution_pressure_waiters
                .borrow()
                .values()
                .any(|generation| *generation == current_generation);
        let actionable = existing_work_actionable || pressure_actionable;
        if actionable {
            self.work_notifier.retry_became_actionable();
        }
    }

    fn future_media_window_identity(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        sequence: &Sequence,
        runtime_scale: mondrian_playback::PreviewResolutionScale,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
    ) -> Option<FutureMediaWindowIdentity> {
        let authoring = snapshot.authoring()?;
        let asset_library_revision = match authoring.asset_library().database_revision() {
            Ok(revision) => revision,
            Err(error) => {
                tracing::debug!(
                    sequence_id = %sequence.id,
                    reason = %error,
                    "future media window bypassed because Asset Library revision was unavailable"
                );
                return None;
            }
        };
        Some(FutureMediaWindowIdentity {
            authoring_session_id: authoring.session_id(),
            author_generation: authoring.author_generation(),
            root_sequence_id: sequence.id,
            root_sequence_revision: sequence.revision,
            effect_registry_revision: mondrian_effects::effect_registry_revision(),
            runtime_scale: self.raster_requirement.get().execution_scale(runtime_scale),
            raster_requirement: self.raster_requirement.get(),
            target_resolution,
            color_context,
            asset_library_revision,
            grain_calibration_revision: self.grain_calibration.borrow().revision(),
            proxy_config: authoring.proxy().config().clone(),
            hardware_admission: self.hardware_decode_admission.get().observation(),
            viewer_cpu_fallback: self.viewer_cpu_fallback_active.get(),
        })
    }

    fn lower_future_media_frame(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        runtime_scale: mondrian_playback::PreviewResolutionScale,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
    ) -> CachedFutureMediaFrame {
        let sequences = snapshot
            .authoring()
            .map(PreviewAuthoringSnapshot::sequences)
            .unwrap_or_default();
        let author_snapshot = snapshot
            .authoring()
            .map(PreviewAuthoringSnapshot::visual_author_snapshot_identity);
        let heterogeneous_graph_budget =
            self.heterogeneous_effect_decision.get().cpu_prefix_grant().graph_execution();
        let mut calibration_keys = Vec::new();
        let mut grain_binding = |binding: PreviewGrainGraphBinding<'_>, graph| {
            self.bind_preview_grain_graph(
                snapshot,
                binding,
                graph,
                super::grain_calibration::PreviewGrainBindingUse::PrefetchPlan,
                |key, _| calibration_keys.push(key.clone()),
            )
        };
        let demands = match collect_preview_timeline_picture_demands_with_programs(
            sequence,
            sequences,
            frame,
            target_resolution,
            runtime_scale,
            self.raster_requirement.get(),
            color_context,
            &self.visual_programs,
            &self.scratch,
            author_snapshot,
            heterogeneous_graph_budget,
            Some(&mut |request| self.resolve_auxiliary_asset(snapshot, request)),
            Some(&mut grain_binding),
        )
        .and_then(|demands| {
            resolve_preview_picture_media_demands(demands, &mut |request| {
                self.resolve_auxiliary_asset(snapshot, request)
            })
        }) {
            Ok(demands) => demands,
            // A sample display cannot freeze before its native picture is
            // decoded. The exact calibration key can still be warmed.
            Err(_) if !calibration_keys.is_empty() => Vec::new(),
            Err(_) => {
                self.future_media_window.borrow_mut().record_evaluation(0);
                return CachedFutureMediaFrame::Unavailable;
            }
        };
        let request_capacity = demands.len() + calibration_keys.len();
        let mut lowering_count = calibration_keys.len();
        let mut frame_keys = HashSet::new();
        let mut requests = Vec::with_capacity(request_capacity);
        let mut push_key = |key: MediaPreviewKey, cpu_working_required: bool| {
            if !frame_keys.insert(key.clone()) {
                return;
            }
            requests.push(self.plan_media_request(
                key,
                PreviewDecodeAccessMode::PlaybackCursor,
                cpu_working_required,
            ));
        };
        for key in calibration_keys {
            push_key(key, false);
        }
        for demand in demands {
            lowering_count = lowering_count.saturating_add(1);
            let key = match self.media_preview_key_for_timeline_request(
                snapshot,
                &demand,
                MediaKeyIntent::Demand {
                    quality: crate::app::preview_quality::preview_representation_quality(
                        self.raster_requirement.get().execution_scale(runtime_scale),
                    ),
                    proxy_demands,
                    record_color_rejection: false,
                    request_missing_proxy_generation: false,
                },
            ) {
                Ok(key) => key,
                Err(_) => {
                    self.future_media_window.borrow_mut().record_evaluation(lowering_count);
                    return CachedFutureMediaFrame::Unavailable;
                }
            };
            push_key(key, demand.requires_cpu_working_frame());
        }
        self.future_media_window.borrow_mut().record_evaluation(lowering_count);
        CachedFutureMediaFrame::Complete(requests.into())
    }

    fn cached_future_media_frame(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        runtime_scale: mondrian_playback::PreviewResolutionScale,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
        source_observations: &mut FutureMediaSourceObservationMemo,
    ) -> CachedFutureMediaFrame {
        let Some(identity) = self.future_media_window_identity(
            snapshot,
            sequence,
            runtime_scale,
            target_resolution,
            color_context.clone(),
        ) else {
            self.future_media_window.borrow_mut().clear_lowering_plans();
            return self.lower_future_media_frame(
                snapshot,
                proxy_demands,
                sequence,
                frame,
                runtime_scale,
                target_resolution,
                color_context,
            );
        };
        let cached_plan = { self.future_media_window.borrow_mut().get(identity.clone(), frame) };
        if let Some(plan) = cached_plan {
            let observations_before = source_observations.observation_count();
            let sources_match = future_media_frame_sources_match(&plan, source_observations);
            let new_observations =
                source_observations.observation_count().saturating_sub(observations_before);
            self.future_media_window
                .borrow_mut()
                .record_source_fingerprint_observations(new_observations);
            if sources_match {
                self.future_media_window.borrow_mut().record_cache_hit();
                return plan;
            }
            self.future_media_window.borrow_mut().remove(frame);
        }
        let plan = self.lower_future_media_frame(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            runtime_scale,
            target_resolution,
            color_context,
        );
        if matches!(plan, CachedFutureMediaFrame::Complete(_)) {
            self.future_media_window.borrow_mut().insert(identity, frame, plan.clone());
        }
        plan
    }

    /// A ready GPU candidate must cross its current presentation boundary
    /// before optional future planning consumes its remaining frame budget.
    /// Priming and demand-free observations retain their existing refill path.
    pub(super) fn schedule_gpu_candidate_prefetches(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        target_width: u32,
        target_height: u32,
    ) {
        let transport = snapshot.transport();
        if transport.is_playing() && !transport.is_priming() && transport.demand().is_some() {
            return;
        }
        self.schedule_media_prefetches(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            target_width,
            target_height,
        );
    }

    /// Refill through the same Preview owner after the Adapter has committed
    /// an exact GPU picture and Playback has consumed its current ticket.
    /// No deferred queue or new admission authority is needed: a fresh owner
    /// snapshot supplies the same bounded future planner and resource grants.
    pub(crate) fn prefetch_after_gpu_presentation(
        &self,
        request: PreviewFrameExecutionRequest<'_>,
    ) {
        let snapshot = request.snapshot();
        let transport = snapshot.transport();
        if !transport.is_playing()
            || transport.is_priming()
            || transport.is_speculative_preparation()
            || transport.demand().is_some()
            || self.viewer_cpu_fallback_active.get()
        {
            return;
        }
        let Some(output) = self.registered_exact_current_gpu_output_key() else {
            return;
        };
        let Some(sequence) =
            snapshot.authoring().and_then(PreviewAuthoringSnapshot::active_sequence)
        else {
            return;
        };
        if output.sequence_id != sequence.id {
            return;
        }
        self.schedule_media_prefetches(
            snapshot,
            request.proxy_demands(),
            sequence,
            transport.current_frame().max(0),
            output.width,
            output.height,
        );
        self.scheduler.prune_obsolete();
    }

    pub(super) fn schedule_media_prefetches(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        target_width: u32,
        target_height: u32,
    ) -> FutureMediaPrefetchReadiness {
        self.schedule_media_prefetches_with_priming_current(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            target_width,
            target_height,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule_media_prefetches_with_priming_current(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        target_width: u32,
        target_height: u32,
        allow_resident_priming_current: bool,
    ) -> FutureMediaPrefetchReadiness {
        let mut observation = PreviewWorkObservation::new(frame, "prefetch-admission");
        self.synchronize_visual_program_authoring_session(snapshot);
        let transport = snapshot.transport();
        if !transport.is_playing() {
            return FutureMediaPrefetchReadiness::READY;
        }
        if transport.is_speculative_preparation() {
            // A ticketless successor/lookahead request owns exactly one
            // prepared frame. Letting it recursively plan the ordinary future
            // window performs source revalidation and Timeline lowering on the
            // realtime coordinator without current-presentation authority.
            // The visible current/priming turn remains the sole recurring
            // prefetch owner.
            return FutureMediaPrefetchReadiness::READY;
        }
        self.future_media_window.borrow_mut().reconcile_cold_preparation(
            || self.scheduler.active_keys(),
            |key| self.frame_store.borrow_mut().media_frame(key),
        );
        let mut future_admission_allowed = transport.allows_future_media_admission(Instant::now());
        if self.playback_sustained_pressure_active() {
            bump(&self.metrics.playback_prefetch_skipped_sustained_pressure);
            return FutureMediaPrefetchReadiness::PENDING;
        }
        let worker_queue = self.jobs.diagnostics();
        if worker_queue.queued_current_jobs > 0 || worker_queue.in_flight_current_jobs > 0 {
            bump(&self.metrics.prefetch_skipped_current_work);
        }
        let prefetch_pressure = worker_queue
            .queued_prefetch_jobs
            .saturating_add(worker_queue.in_flight_prefetch_jobs);
        let prefetch_window_frames =
            media_preview_forward_prefetch_window_frames(sequence.settings.frame_rate);
        self.record_playback_forward_prefetch_window(prefetch_window_frames);
        let Some(prefetch_window_frames) = prefetch_window_frames else {
            return FutureMediaPrefetchReadiness::READY;
        };
        let playback_direction = transport.playback_direction();
        let Some(authoring) = snapshot.authoring() else {
            return FutureMediaPrefetchReadiness::READY;
        };
        let author_snapshot = authoring.visual_author_snapshot_identity();
        let color_context =
            match sequence.settings.root_program_color_context(authoring.color_environment()) {
                Ok(context) => context,
                Err(error) => {
                    tracing::debug!(
                        sequence_id = %sequence.id,
                        reason = %error,
                        "skipping Preview prefetch for invalid Program color context"
                    );
                    return FutureMediaPrefetchReadiness::READY;
                }
            };
        let mut cold_activation_only = false;
        if !future_admission_allowed && transport.demand().is_some() {
            let current_base_frame = match playback_direction {
                PreviewPlaybackDirection::Forward => frame.saturating_sub(1),
                PreviewPlaybackDirection::Reverse => frame.saturating_add(1),
            };
            let current_plan = self.plan_future_media_prefix(
                snapshot,
                proxy_demands,
                sequence,
                current_base_frame,
                playback_direction,
                1,
                Some(frame),
                Resolution { width: target_width, height: target_height },
                color_context.clone(),
                0,
            );
            let current_media_closure_ready = current_plan.window_proven_blank
                || (current_plan.preservable_media_frames > 0
                    && current_plan.ready_media_frames == current_plan.preservable_media_frames);
            let current_media_closure_owned =
                current_plan.window_proven_blank || current_plan.preservable_media_frames > 0;
            if !allow_resident_priming_current || !current_media_closure_owned {
                // A pending Priming picture keeps absolute priority until its
                // complete physical media closure has reservation or residency
                // ownership. Future work cannot precede that exact closure.
                bump(&self.metrics.prefetch_skipped_current_pending);
                return FutureMediaPrefetchReadiness::PENDING;
            }
            future_admission_allowed = transport
                .priming_work_deadline()
                .is_some_and(|deadline| Instant::now() < deadline);
            cold_activation_only = !current_media_closure_ready;
        }
        // The dedicated preroll-observation seam may admit the complete
        // temporal prefix before Clock start. This recurring scheduler only
        // replenishes bounded physical work; granting it the full Priming
        // window would duplicate that authority and replace ready residency
        // with queued reservations.
        let physical_reservation_limit =
            media_preview_steady_prefetch_reservation_limit(prefetch_window_frames);
        let prefetch_slots_available = if future_admission_allowed {
            physical_reservation_limit.saturating_sub(prefetch_pressure)
        } else {
            0
        };
        if prefetch_slots_available == 0 && future_admission_allowed {
            bump(&self.metrics.prefetch_skipped_prefetch_backlog);
            return FutureMediaPrefetchReadiness::PENDING;
        }
        let preroll_deadline_at = transport.priming_work_deadline();
        let activation_horizon =
            media_preview_cold_activation_lookahead_frames(sequence.settings.frame_rate);
        let horizon_frame = frame.saturating_add(activation_horizon);
        let cached_cold_activation = if playback_direction == PreviewPlaybackDirection::Forward {
            let identity = self.future_media_window_identity(
                snapshot,
                sequence,
                transport.runtime_scale(),
                Resolution { width: target_width, height: target_height },
                color_context.clone(),
            );
            if let Some(identity) = identity {
                let mut window = self.future_media_window.borrow_mut();
                window.activate(identity);
                window.cold_activation(frame, horizon_frame)
            } else {
                None
            }
        } else {
            Some(None)
        };
        if !future_admission_allowed && cached_cold_activation.is_none() {
            // An expired Priming grant may still observe the exact activation
            // it admitted earlier, but it cannot discover or admit new work.
            return FutureMediaPrefetchReadiness::PENDING;
        }
        // Discover the next distinct source before planning admissions so
        // both the near window and the cold activation use one canonical
        // author snapshot. Playing nevertheless admits the immediate source
        // continuation first: a cold-source top-up must never occupy the sole
        // Playback worker ahead of the next presentation frame. Priming keeps
        // the atomic cold-activation-first rule after the exact current
        // closure is owned because its clock has not started yet.
        observation.next("prefetch-discovery");
        let distinct_activation_frame = match cached_cold_activation {
            Some(activation_frame) => activation_frame,
            None if prefetch_slots_available > 0
                && playback_direction == PreviewPlaybackDirection::Forward =>
            {
                let activation_frame = self.next_distinct_physical_source_frame(
                    snapshot,
                    proxy_demands,
                    sequence,
                    frame,
                    horizon_frame,
                    Resolution { width: target_width, height: target_height },
                    color_context.clone(),
                );
                if activation_frame.is_some() {
                    self.future_media_window
                        .borrow_mut()
                        .remember_cold_activation(frame, activation_frame);
                }
                activation_frame
            }
            None => None,
        };
        observation.next("prefetch-immediate");
        let mut bounded_cold_activation_ready = true;
        let mut bounded_cold_activation_frame = distinct_activation_frame;
        let mut remaining_prefetch_jobs = prefetch_slots_available;
        let prioritize_immediate = !transport.is_priming() && !cold_activation_only;
        let mut immediate_window_proven_blank = false;
        let mut immediate_closure = None;
        if prioritize_immediate {
            let immediate_plan = self.plan_future_media_prefix(
                snapshot,
                proxy_demands,
                sequence,
                frame,
                playback_direction,
                1,
                (playback_direction == PreviewPlaybackDirection::Reverse).then_some(0),
                Resolution { width: target_width, height: target_height },
                color_context.clone(),
                remaining_prefetch_jobs,
            );
            immediate_window_proven_blank = immediate_plan.window_proven_blank;
            immediate_closure = immediate_plan.first_media_frame.clone();
            let immediate_closure_planned =
                immediate_plan.window_proven_blank || immediate_plan.preservable_media_frames > 0;
            let immediate_requests = immediate_plan.requests.len();
            let immediate_scheduled = self.admit_future_media_prefix(
                immediate_plan,
                preroll_deadline_at,
                playback_direction,
            );
            remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(immediate_scheduled);
            if !immediate_closure_planned || immediate_scheduled < immediate_requests {
                // Planning is atomic per picture, but a blocked nearest closure
                // must also form a frontier across the separate cold-source
                // plan. Farther work cannot spend its unclaimed capacity.
                return FutureMediaPrefetchReadiness {
                    bounded_cold_activation_ready: distinct_activation_frame.is_none(),
                    bounded_cold_activation_frame: distinct_activation_frame,
                };
            }
        }
        let admit_steady_prefix = |slots| {
            let plan = self.plan_future_media_prefix(
                snapshot,
                proxy_demands,
                sequence,
                frame,
                playback_direction,
                prefetch_window_frames,
                (playback_direction == PreviewPlaybackDirection::Reverse).then_some(0),
                Resolution { width: target_width, height: target_height },
                color_context.clone(),
                slots,
            );
            let window_proven_blank = plan.window_proven_blank;
            let admission_limit_reached = plan.admission_limit_reached;
            let scheduled =
                self.admit_future_media_prefix(plan, preroll_deadline_at, playback_direction);
            (window_proven_blank, scheduled, admission_limit_reached)
        };
        let mut admitted_steady_window = None;
        observation.next("prefetch-cold");
        if let Some(activation_frame) = distinct_activation_frame {
            let plan_activation = |slots| {
                self.plan_future_media_prefix(
                    snapshot,
                    proxy_demands,
                    sequence,
                    activation_frame.saturating_sub(1),
                    PreviewPlaybackDirection::Forward,
                    1,
                    Some(activation_frame),
                    Resolution { width: target_width, height: target_height },
                    color_context.clone(),
                    slots,
                )
            };
            let mut activation_plan = plan_activation(remaining_prefetch_jobs);
            let mut source_coverage_guards = Vec::new();
            let mut cursor_coverage_guards = Vec::new();
            let mut shared_cursor_sources = Vec::new();
            let mut nearest_guards = Vec::new();
            self.future_media_window
                .borrow_mut()
                .assign_cold_activation_worker_affinity(&activation_plan);
            // Logical lowering survives a rejected full-picture reservation.
            // Derive unowned distinct source work from that same canonical closure.
            let source_preparations = activation_plan
                .first_media_frame
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|request| {
                    let source = request.key.decode.source();
                    !source.is_still_image()
                        && immediate_closure
                            .as_deref()
                            .unwrap_or(&[])
                            .iter()
                            .all(|near| near.key.decode.source() != source)
                        && !self.scheduler.has_pending_key(&request.key)
                        && self.failed_media_key(&request.key).is_none()
                        && self.frame_store.borrow_mut().media_frame(&request.key).is_none()
                })
                .cloned()
                .collect::<Vec<_>>();
            let shared_near_sources =
                self.future_media_window.borrow().cold_activation_shared_near_sources(
                    &source_preparations,
                    immediate_closure.as_deref().unwrap_or(&[]),
                    self.decode_worker_count,
                );
            let shares_near_worker = prioritize_immediate && !shared_near_sources.is_empty();
            let mut source_preparation_allowed = !shares_near_worker;
            if shares_near_worker {
                drop(activation_plan);
                observation.next("prefetch-window");
                let can_open = if let Some(coverage_frames) =
                    self.cold_activation_covering_frames(transport, prefetch_window_frames)
                {
                    // The immediate complete picture keeps first claim.
                    // Establish the blocked owner's coverage before chasing
                    // the other worker's farther missing inputs. Otherwise
                    // those refills consume the slot needed by the cold source
                    // and repeatedly evict each other at one coordinate.
                    let mut nearest = self.plan_future_media_prefix_scoped(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        playback_direction,
                        1,
                        None,
                        Resolution { width: target_width, height: target_height },
                        color_context.clone(),
                        remaining_prefetch_jobs,
                        FutureMediaPrefixScope::CompleteFrames,
                    );
                    let nearest_owned = !nearest.admission_limit_reached;
                    let nearest_requests = nearest.requests.len();
                    admitted_steady_window = Some(nearest.window_proven_blank);
                    nearest_guards = std::mem::take(&mut nearest.resident_guards);
                    let scheduled = self.admit_future_media_prefix(
                        nearest,
                        preroll_deadline_at,
                        playback_direction,
                    );
                    remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(scheduled);
                    if nearest_owned && scheduled == nearest_requests {
                        // The canonical plan ends before the activation. Near
                        // that endpoint, require every remaining interval, not
                        // nonexistent intervals beyond the plan's own bound.
                        // Missing old-source pictures still prevent the open.
                        let remaining_intervals = usize::try_from(
                            activation_frame.saturating_sub(frame).saturating_sub(1),
                        )
                        .unwrap_or(usize::MAX);
                        let coverage_frames = coverage_frames.min(remaining_intervals);
                        let mut coverage = self.plan_future_media_prefix_scoped(
                            snapshot,
                            proxy_demands,
                            sequence,
                            frame,
                            playback_direction,
                            coverage_frames,
                            Some(activation_frame.saturating_sub(1)),
                            Resolution { width: target_width, height: target_height },
                            color_context.clone(),
                            remaining_prefetch_jobs,
                            FutureMediaPrefixScope::SourceCoverage(&shared_near_sources),
                        );
                        let resident_coverage = coverage.ready_media_frames == coverage_frames
                            && coverage.preservable_media_frames == coverage_frames;
                        tracing::debug!(
                            frame,
                            activation_frame,
                            coverage_frames,
                            ready_frames = coverage.ready_media_frames,
                            preservable_frames = coverage.preservable_media_frames,
                            frontier = coverage.admission_limit_reached,
                            missing_requests = coverage.requests.len(),
                            remaining_prefetch_jobs,
                            resident_coverage,
                            "cold source worker coverage admission"
                        );
                        source_coverage_guards = std::mem::take(&mut coverage.resident_guards);
                        let scheduled = self.admit_future_media_prefix(
                            coverage,
                            preroll_deadline_at,
                            playback_direction,
                        );
                        remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(scheduled);
                        resident_coverage
                    } else {
                        false
                    }
                } else {
                    // Without a finite observed preparation cost/Engine period,
                    // retain the conservative complete-window protection.
                    let (window_proven_blank, scheduled, frontier) =
                        admit_steady_prefix(remaining_prefetch_jobs);
                    admitted_steady_window = Some(window_proven_blank);
                    remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(scheduled);
                    !frontier
                };
                observation.next("prefetch-cold");
                activation_plan =
                    plan_activation(if can_open { remaining_prefetch_jobs } else { 0 });
                source_preparation_allowed = can_open;
            }
            if prioritize_immediate {
                // A persistent layer can reuse the same worker-local Session
                // across an edit while restarting its source sample. Preparing
                // that far input also moves the active cursor, even though no
                // distinct source needs to open. Every intervening sample of
                // that source must be resident before this out-of-order decode.
                // Independent cold sources may still use the partial-source
                // preparation below; their worker coverage is unchanged.
                shared_cursor_sources = activation_plan
                    .first_media_frame
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter(|request| {
                        let source = request.key.decode.source();
                        !source.is_still_image()
                            && immediate_closure
                                .as_deref()
                                .unwrap_or(&[])
                                .iter()
                                .any(|near| near.key.decode.source() == source)
                            && !self.scheduler.has_pending_key(&request.key)
                            && self.frame_store.borrow_mut().media_frame(&request.key).is_none()
                    })
                    .map(|request| request.key.decode.source().clone())
                    .collect::<Vec<_>>();
                if !shared_cursor_sources.is_empty() {
                    let remaining_intervals =
                        usize::try_from(activation_frame.saturating_sub(frame).saturating_sub(1))
                            .unwrap_or(usize::MAX);
                    let cursor_coverage = if remaining_intervals <= prefetch_window_frames {
                        Some(self.plan_future_media_prefix_scoped(
                            snapshot,
                            proxy_demands,
                            sequence,
                            frame,
                            playback_direction,
                            remaining_intervals,
                            Some(activation_frame.saturating_sub(1)),
                            Resolution { width: target_width, height: target_height },
                            color_context.clone(),
                            0,
                            FutureMediaPrefixScope::SourceCoverage(&shared_cursor_sources),
                        ))
                    } else {
                        None
                    };
                    if let Some(mut coverage) = cursor_coverage.filter(|coverage| {
                        coverage.ready_media_frames == remaining_intervals
                            && coverage.preservable_media_frames == remaining_intervals
                    }) {
                        cursor_coverage_guards.append(&mut coverage.resident_guards);
                    } else {
                        activation_plan = plan_activation(0);
                    }
                }
            }
            if source_preparation_allowed
                && remaining_prefetch_jobs > 0
                && activation_plan.admission_limit_reached
                && activation_plan.preservable_media_frames == 0
                && let Some(request) = source_preparations.into_iter().next()
            {
                // One physical source can open without an already-active source's
                // restart. Keep the rejected full-picture readiness counts zero.
                // The same Store/Broker validates this exact decode reservation.
                activation_plan.requests.push(request);
            }
            bounded_cold_activation_ready = activation_plan.preservable_media_frames > 0
                && activation_plan.ready_media_frames == activation_plan.preservable_media_frames;
            let preparation_guards = if bounded_cold_activation_ready {
                Vec::new()
            } else {
                activation_plan
                    .first_media_frame
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|request| {
                        self.frame_store
                            .borrow_mut()
                            .media_frame(&request.key)
                            .map(|frame| (request.key.clone(), frame))
                    })
                    .collect()
            };
            if bounded_cold_activation_ready {
                self.future_media_window.borrow_mut().retain_cold_activation_residency(
                    activation_frame,
                    std::mem::take(&mut activation_plan.resident_guards),
                );
            }
            let preparation_work_keys = activation_plan
                .requests
                .iter()
                .map(|request| request.key.clone())
                .collect::<Vec<_>>();
            let activation_scheduled = self.admit_future_media_prefix(
                activation_plan,
                preroll_deadline_at,
                PreviewPlaybackDirection::Forward,
            );
            remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(activation_scheduled);
            if activation_scheduled > 0 {
                let active_work_keys = self.scheduler.active_keys();
                if !preparation_work_keys.iter().any(|key| {
                    active_work_keys.contains(key)
                        && shared_cursor_sources.contains(key.decode.source())
                }) {
                    cursor_coverage_guards.clear();
                }
                self.future_media_window.borrow_mut().retain_cold_preparation(
                    activation_frame,
                    preparation_guards,
                    source_coverage_guards,
                    cursor_coverage_guards,
                    preparation_work_keys
                        .into_iter()
                        .filter(|key| active_work_keys.contains(key))
                        .collect(),
                );
                if shares_near_worker && remaining_prefetch_jobs > 0 {
                    // The cold work now owns its actual reservation and source
                    // coverage. The independent worker may fill the nearest
                    // missing picture with the remaining physical headroom.
                    let nearest = self.plan_future_media_prefix_scoped(
                        snapshot,
                        proxy_demands,
                        sequence,
                        frame,
                        playback_direction,
                        prefetch_window_frames,
                        None,
                        Resolution { width: target_width, height: target_height },
                        color_context.clone(),
                        remaining_prefetch_jobs,
                        FutureMediaPrefixScope::FirstMissingFrame,
                    );
                    let scheduled = self.admit_future_media_prefix(
                        nearest,
                        preroll_deadline_at,
                        playback_direction,
                    );
                    remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(scheduled);
                }
            }
            // Keep complete-picture guards through both actual admissions;
            // only the blocked owner's coverage survives this turn.
            drop(nearest_guards);
        }

        let immediate_window_proven_blank = if cold_activation_only {
            remaining_prefetch_jobs = 0;
            false
        } else if prioritize_immediate {
            immediate_window_proven_blank
        } else {
            let immediate_plan = self.plan_future_media_prefix(
                snapshot,
                proxy_demands,
                sequence,
                frame,
                playback_direction,
                1,
                (playback_direction == PreviewPlaybackDirection::Reverse).then_some(0),
                Resolution { width: target_width, height: target_height },
                color_context.clone(),
                remaining_prefetch_jobs,
            );
            let window_proven_blank = immediate_plan.window_proven_blank;
            let immediate_scheduled = self.admit_future_media_prefix(
                immediate_plan,
                preroll_deadline_at,
                playback_direction,
            );
            remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(immediate_scheduled);
            window_proven_blank
        };

        // Priming has a separate preroll owner for the complete near prefix.
        // Once this scheduler has serviced the immediate frame and reserved
        // the discovered cold activation, admitting another rolling frame can
        // evict that activation before the preroll owner observes and pins its
        // completion. Playing retains the ordinary temporal-window top-up.
        let steady_admission_slots = if transport.is_priming() {
            0
        } else {
            remaining_prefetch_jobs
        };
        observation.next("prefetch-window");
        let steady_window_proven_blank = match admitted_steady_window {
            Some(window_proven_blank) => immediate_window_proven_blank && window_proven_blank,
            None => {
                let (window_proven_blank, scheduled, _) =
                    admit_steady_prefix(steady_admission_slots);
                remaining_prefetch_jobs = remaining_prefetch_jobs.saturating_sub(scheduled);
                immediate_window_proven_blank && window_proven_blank
            }
        };
        if remaining_prefetch_jobs > 0
            && distinct_activation_frame.is_none()
            && cached_cold_activation.is_none()
            && steady_window_proven_blank
            && playback_direction == PreviewPlaybackDirection::Forward
        {
            let after_frame = frame.saturating_add(prefetch_window_frames as i64);
            let activation_frame = {
                let mut programs = self.visual_programs.borrow_mut();
                mondrian_renderer::next_bound_prepared_visual_media_demand_frame(
                    sequence,
                    authoring.sequences(),
                    after_frame,
                    horizon_frame,
                    |candidate| {
                        programs
                            .bind_author_snapshot(author_snapshot, candidate)
                            .map_err(|error| error.to_string())
                    },
                )
            };
            match activation_frame {
                Ok(Some(activation_frame)) => {
                    bounded_cold_activation_frame = Some(activation_frame);
                    self.future_media_window
                        .borrow_mut()
                        .remember_cold_activation(frame, Some(activation_frame));
                    let mut activation_plan = self.plan_future_media_prefix(
                        snapshot,
                        proxy_demands,
                        sequence,
                        activation_frame.saturating_sub(1),
                        PreviewPlaybackDirection::Forward,
                        1,
                        Some(activation_frame),
                        Resolution { width: target_width, height: target_height },
                        color_context,
                        remaining_prefetch_jobs,
                    );
                    self.future_media_window
                        .borrow_mut()
                        .assign_cold_activation_worker_affinity(&activation_plan);
                    bounded_cold_activation_ready = activation_plan.preservable_media_frames > 0
                        && activation_plan.ready_media_frames
                            == activation_plan.preservable_media_frames;
                    if bounded_cold_activation_ready {
                        self.future_media_window.borrow_mut().retain_cold_activation_residency(
                            activation_frame,
                            std::mem::take(&mut activation_plan.resident_guards),
                        );
                    }
                    self.admit_future_media_prefix(
                        activation_plan,
                        preroll_deadline_at,
                        PreviewPlaybackDirection::Forward,
                    );
                }
                Ok(None) => {
                    self.future_media_window.borrow_mut().remember_cold_activation(frame, None)
                }
                Err(error) => {
                    bounded_cold_activation_ready = false;
                    tracing::debug!(
                        sequence_id = %sequence.id,
                        after_frame,
                        horizon_frame,
                        reason = %error,
                        "canonical prepared visual range lookahead was unavailable"
                    );
                }
            }
        } else if distinct_activation_frame.is_none()
            && cached_cold_activation.is_none()
            && !steady_window_proven_blank
            && playback_direction == PreviewPlaybackDirection::Forward
        {
            self.future_media_window.borrow_mut().remember_cold_activation(frame, None);
        }
        FutureMediaPrefetchReadiness {
            bounded_cold_activation_ready,
            bounded_cold_activation_frame,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_bounded_cold_activation(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        current_frame: i64,
        target_width: u32,
        target_height: u32,
        color_context: ProgramColorContext,
    ) -> Option<FutureMediaPrefetchReadiness> {
        if snapshot.transport().playback_direction() != PreviewPlaybackDirection::Forward {
            return Some(FutureMediaPrefetchReadiness::READY);
        }
        let horizon_frame = current_frame.saturating_add(
            media_preview_cold_activation_lookahead_frames(sequence.settings.frame_rate),
        );
        let identity = self.future_media_window_identity(
            snapshot,
            sequence,
            snapshot.transport().runtime_scale(),
            Resolution { width: target_width, height: target_height },
            color_context.clone(),
        )?;
        let activation_frame = {
            let mut window = self.future_media_window.borrow_mut();
            window.activate(identity);
            window.cold_activation(current_frame, horizon_frame)?
        };
        let Some(activation_frame) = activation_frame else {
            return Some(FutureMediaPrefetchReadiness::READY);
        };
        let mut activation_plan = self.plan_future_media_prefix(
            snapshot,
            proxy_demands,
            sequence,
            activation_frame.saturating_sub(1),
            PreviewPlaybackDirection::Forward,
            1,
            Some(activation_frame),
            Resolution { width: target_width, height: target_height },
            color_context,
            0,
        );
        let bounded_cold_activation_ready = activation_plan.preservable_media_frames > 0
            && activation_plan.ready_media_frames == activation_plan.preservable_media_frames;
        if bounded_cold_activation_ready {
            self.future_media_window.borrow_mut().retain_cold_activation_residency(
                activation_frame,
                std::mem::take(&mut activation_plan.resident_guards),
            );
        }
        Some(FutureMediaPrefetchReadiness {
            bounded_cold_activation_ready,
            bounded_cold_activation_frame: Some(activation_frame),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn next_distinct_physical_source_frame(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        current_frame: i64,
        horizon_frame: i64,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
    ) -> Option<i64> {
        if current_frame >= horizon_frame {
            return None;
        }
        let authoring = snapshot.authoring()?;
        let runtime_scale = snapshot.transport().runtime_scale();
        let mut source_observations = FutureMediaSourceObservationMemo::default();
        let current_asset_ids = match self.cached_future_media_frame(
            snapshot,
            proxy_demands,
            sequence,
            current_frame,
            runtime_scale,
            target_resolution,
            color_context.clone(),
            &mut source_observations,
        ) {
            CachedFutureMediaFrame::Complete(requests) if !requests.is_empty() => {
                requests.iter().map(|request| request.key.asset_id).collect::<BTreeSet<_>>()
            }
            CachedFutureMediaFrame::Complete(_) | CachedFutureMediaFrame::Unavailable => {
                return None;
            }
        };
        let author_snapshot = authoring.visual_author_snapshot_identity();
        let result = {
            let mut programs = self.visual_programs.borrow_mut();
            // A seek or semantic invalidation can leave us just before a cut
            // without a memo. Searching from the rolling window's far edge
            // would open the new source at a later sample or skip a short
            // clip entirely. Only the blank-window path can skip that prefix.
            mondrian_renderer::next_bound_prepared_visual_new_asset_frame(
                sequence,
                authoring.sequences(),
                current_frame,
                horizon_frame,
                &current_asset_ids,
                |candidate| {
                    programs
                        .bind_author_snapshot(author_snapshot, candidate)
                        .map_err(|error| error.to_string())
                },
            )
        };
        match result {
            Ok(frame) => frame,
            Err(error) => {
                tracing::debug!(
                    sequence_id = %sequence.id,
                    current_frame,
                    horizon_frame,
                    reason = %error,
                    "canonical distinct-media activation query was unavailable"
                );
                None
            }
        }
    }

    pub(super) fn cold_activation_covering_frames(
        &self,
        transport: PreviewTransportSnapshot,
        temporal_ceiling: usize,
    ) -> Option<usize> {
        let classes = self.metrics.decode_access_mode_profiles.get().playback_cursor.work_classes;
        let mut observed = classes.session_opened.latency_buckets;
        for duration in [
            self.metrics.decode_startup_preroll_max_duration_us.get(),
            classes.session_replaced.max_duration_us,
            // A retained decoder Session still blocks its worker while a cold
            // activation seeks. Its physical preparation cost must protect
            // the near source just like opening or replacing that Session.
            classes.reused_seek.max_duration_us,
        ] {
            if duration > 0 {
                observed.record(duration);
            }
        }
        let opening_ns = Duration::from_micros(observed.max_upper_bound_us()?).as_nanos();
        let period_ns = transport.frame_period()?.as_nanos();
        // Use the existing observed maximum's finite bucket envelope plus
        // one presentation boundary. This predicts speculative coverage;
        // it never renews a demand deadline or declares a frame Ready.
        let frames = opening_ns
            .checked_div(period_ns)?
            .checked_add(u128::from(!opening_ns.is_multiple_of(period_ns)))?
            .checked_add(1)?;
        let frames = usize::try_from(frames).ok()?;
        (frames <= temporal_ceiling).then_some(frames)
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_future_media_prefix(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        current_frame: i64,
        playback_direction: PreviewPlaybackDirection,
        max_future_frames: usize,
        terminal_frame: Option<i64>,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
        max_new_jobs: usize,
    ) -> FutureMediaPrefixPlan {
        self.plan_future_media_prefix_scoped(
            snapshot,
            proxy_demands,
            sequence,
            current_frame,
            playback_direction,
            max_future_frames,
            terminal_frame,
            target_resolution,
            color_context,
            max_new_jobs,
            FutureMediaPrefixScope::CompleteFrames,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_future_media_prefix_scoped(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        current_frame: i64,
        playback_direction: PreviewPlaybackDirection,
        max_future_frames: usize,
        terminal_frame: Option<i64>,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
        max_new_jobs: usize,
        scope: FutureMediaPrefixScope<'_>,
    ) -> FutureMediaPrefixPlan {
        let mut plan = FutureMediaPrefixPlan::default();
        let mut accepted_keys = self.scheduler.pending_keys().into_iter().collect::<HashSet<_>>();
        let mut resident_keys = HashSet::new();
        let mut ready_prefix = true;
        let mut remaining_jobs = max_new_jobs;
        let transport = snapshot.transport();
        let runtime_scale = transport.runtime_scale();
        let mut source_observations = FutureMediaSourceObservationMemo::default();

        for offset in 1..=max_future_frames {
            let Some(frame) = transport.playback_frame_at_offset_from(current_frame, offset) else {
                break;
            };
            let crossed_terminal = terminal_frame.is_some_and(|terminal_frame| {
                if playback_direction == PreviewPlaybackDirection::Forward {
                    frame > terminal_frame
                } else {
                    frame < terminal_frame
                }
            });
            if crossed_terminal {
                break;
            }
            let mut requests = match self.cached_future_media_frame(
                snapshot,
                proxy_demands,
                sequence,
                frame,
                runtime_scale,
                target_resolution,
                color_context.clone(),
                &mut source_observations,
            ) {
                CachedFutureMediaFrame::Complete(requests) => requests,
                CachedFutureMediaFrame::Unavailable => {
                    plan.window_proven_blank = false;
                    plan.admission_limit_reached = true;
                    break;
                }
            };
            if let FutureMediaPrefixScope::SourceCoverage(sources) = scope {
                let selected = requests
                    .iter()
                    .filter(|request| sources.contains(request.key.decode.source()))
                    .cloned()
                    .collect::<Vec<_>>();
                requests = selected.into();
                if requests.is_empty() {
                    // The canonical Program needs no work from this owner at
                    // this coordinate; it still covers one runtime interval.
                    plan.preservable_media_frames += 1;
                    if ready_prefix {
                        plan.ready_media_frames += 1;
                    }
                    continue;
                }
            }
            if requests.is_empty() {
                continue;
            }
            plan.window_proven_blank = false;
            if plan.first_media_frame.is_none() {
                plan.first_media_frame = Some(Arc::clone(&requests));
            }
            if matches!(scope, FutureMediaPrefixScope::FirstMissingFrame) {
                plan.retain_frontier_guards(&requests, &mut resident_keys);
            }

            let mut trial_resident_guards = Vec::new();
            let mut missing = Vec::new();
            let mut frame_ready = true;
            let mut frontier = false;
            for request in requests.iter() {
                let key = &request.key;
                if resident_keys.contains(key) {
                    continue;
                }
                if let Some(frame) = self.frame_store.borrow_mut().media_frame(key) {
                    accepted_keys.insert(key.clone());
                    resident_keys.insert(key.clone());
                    trial_resident_guards.push((key.clone(), frame));
                    continue;
                }
                if accepted_keys.contains(key) {
                    frame_ready = false;
                    continue;
                }
                frame_ready = false;
                if self.failed_media_key(key).is_some() {
                    frontier = true;
                    break;
                }
                missing.push(request.clone());
            }
            if frontier {
                plan.admission_limit_reached = true;
                break;
            }

            // Trial guards participate in headroom, but must not survive a
            // rejected farther frame: otherwise that frame could block a
            // previously accepted nearer missing request during admission.
            let mut headroom = self.frame_store.borrow().media_prefetch_headroom();
            let prior_requests_fit = plan.requests.iter().all(|request| {
                headroom.try_reserve_many(
                    request.reservation.entries,
                    request.reservation.cpu_bytes,
                    request.reservation.decoder_resource_units,
                )
            });
            if !prior_requests_fit {
                plan.admission_limit_reached = true;
                break;
            }
            let required_requests = missing.len();
            let mut frame_headroom = headroom;
            let complete_frame_fits = required_requests <= remaining_jobs
                && missing.iter().all(|request| {
                    frame_headroom.try_reserve_many(
                        request.reservation.entries,
                        request.reservation.cpu_bytes,
                        request.reservation.decoder_resource_units,
                    )
                });
            if !complete_frame_fits {
                plan.admission_limit_reached = true;
                // Never publish a partial physical closure. A multi-layer
                // native frame must acquire every surface before nearer work
                // can consume any of its grant.
                break;
            }
            for guard in &mut plan.resident_guards {
                if requests.iter().any(|request| request.key == guard.key) {
                    guard.through_frame = guard.through_frame.max(frame);
                }
            }
            for (key, guard) in trial_resident_guards {
                plan.resident_guards.push(FutureMediaResidentFrame {
                    key,
                    through_frame: frame,
                    _frame: guard,
                });
            }
            for request in missing {
                accepted_keys.insert(request.key.clone());
                plan.requests.push(request);
            }
            remaining_jobs = remaining_jobs.saturating_sub(required_requests);
            plan.preservable_media_frames = plan.preservable_media_frames.saturating_add(1);
            ready_prefix &= frame_ready;
            if ready_prefix {
                plan.ready_media_frames = plan.ready_media_frames.saturating_add(1);
            }
            if matches!(scope, FutureMediaPrefixScope::FirstMissingFrame) && !frame_ready {
                break;
            }
        }
        if matches!(scope, FutureMediaPrefixScope::FirstMissingFrame) && ready_prefix {
            // With no missing picture, only the closest complete closure is
            // needed here; source coverage protects the blocked worker's inputs.
            plan.retain_frontier_guards(&[], &mut resident_keys);
        }
        // Near-to-far lookup necessarily touches the Store LRU in the wrong
        // direction. Re-touch the accepted prefix far-to-near so later
        // pressure prefers the nearest complete dependency closure.
        for guard in plan.resident_guards.iter().rev() {
            let _ = self.frame_store.borrow_mut().media_frame(&guard.key);
        }
        plan
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn future_media_prefix_keys_for_test(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        current_frame: i64,
        max_future_frames: usize,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
    ) -> Vec<MediaPreviewKey> {
        let playback_direction = snapshot.transport().playback_direction();
        self.plan_future_media_prefix(
            snapshot,
            proxy_demands,
            sequence,
            current_frame,
            playback_direction,
            max_future_frames,
            (playback_direction == PreviewPlaybackDirection::Reverse).then_some(0),
            target_resolution,
            color_context,
            max_future_frames.saturating_mul(64).max(1),
        )
        .requests
        .into_iter()
        .map(|request| request.key)
        .collect()
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn future_media_frame_keys_at_scale_for_test(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        runtime_scale: mondrian_playback::PreviewResolutionScale,
        target_resolution: Resolution,
        color_context: ProgramColorContext,
    ) -> Option<Vec<MediaPreviewKey>> {
        let mut source_observations = FutureMediaSourceObservationMemo::default();
        match self.cached_future_media_frame(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            runtime_scale,
            target_resolution,
            color_context,
            &mut source_observations,
        ) {
            CachedFutureMediaFrame::Complete(requests) => {
                Some(requests.iter().map(|request| request.key.clone()).collect())
            }
            CachedFutureMediaFrame::Unavailable => None,
        }
    }

    #[cfg(test)]
    pub(super) fn clear_future_media_window_for_test(&self) {
        self.future_media_window.borrow_mut().clear();
    }

    fn admit_future_media_prefix(
        &self,
        plan: FutureMediaPrefixPlan,
        preroll_deadline_at: Option<Instant>,
        playback_direction: PreviewPlaybackDirection,
    ) -> usize {
        let _resident_guard_count = plan.resident_guards.len();
        if plan.requests.is_empty()
            || self.media_worker_health_failed()
            || !self.decode_residency.admits(PreviewDecodeAccessMode::PlaybackCursor)
        {
            return 0;
        }
        let batch = plan
            .requests
            .iter()
            .map(|request| (request.key.clone(), request.reservation))
            .collect::<Vec<_>>();
        let leases = match self
            .frame_store
            .borrow_mut()
            .reserve_media_prefetch_work_batch(&batch)
        {
            Ok(crate::app::preview_frame_store::MediaPrefetchBatchReservationAdmission::Reserved(
                leases,
            )) => leases,
            Ok(
                crate::app::preview_frame_store::MediaPrefetchBatchReservationAdmission::RetryPlan
                | crate::app::preview_frame_store::MediaPrefetchBatchReservationAdmission::RejectedAggregateCapacity,
            )
            | Err(_) => return 0,
        };
        let generation = self.execution.borrow().generation();
        let resource_scope = mondrian_playback::FrameWorkResourceScope::Media(
            mondrian_playback::MediaWorkReservationIntent::Prefetch,
        );
        let mut scheduled = 0usize;
        for (request, lease) in plan.requests.iter().zip(leases) {
            let worker_affinity = self
                .future_media_window
                .borrow_mut()
                .playback_worker_affinity(request.key.decode.source(), self.decode_worker_count);
            let job = MediaPreviewJob {
                key: request.key.clone(),
                generation,
                priority: MediaPreviewRequestPriority::Prefetch,
                access_mode: PreviewDecodeAccessMode::PlaybackCursor,
                adaptive_hints: PreviewDecodeAdaptiveHints {
                    playback_direction,
                    ..PreviewDecodeAdaptiveHints::default()
                },
                hardware_decode_request: request.hardware_decode_request,
                hardware_decode_device_selector: request.hardware_decode_device_selector,
                enqueued_at: Instant::now(),
                deadline_at: preroll_deadline_at,
                demand_identity: None,
                execution_id: None,
                residency_work: Some(lease),
            };
            let submission = self.scheduler.submit_job(job, resource_scope, Some(worker_affinity));
            let admission = self.media_request_admission_from_submission(
                &request.key,
                generation,
                MediaPreviewRequestPriority::Prefetch,
                PreviewDecodeAccessMode::PlaybackCursor,
                submission,
            );
            match admission {
                MediaPreviewRequestAdmission::Scheduled => {
                    scheduled = scheduled.saturating_add(1);
                }
                MediaPreviewRequestAdmission::ExistingWork
                | MediaPreviewRequestAdmission::AlreadyResident => {}
                MediaPreviewRequestAdmission::DeferredResidencyTransition
                | MediaPreviewRequestAdmission::DeferredAggregateCapacity
                | MediaPreviewRequestAdmission::DeferredExecutionPressure
                | MediaPreviewRequestAdmission::ExpiredPrerollDeadline
                | MediaPreviewRequestAdmission::BlockedCurrentDemand
                | MediaPreviewRequestAdmission::BlockedAggregateCapacity
                | MediaPreviewRequestAdmission::InvalidMediaIdentity
                | MediaPreviewRequestAdmission::InvalidScheduling
                | MediaPreviewRequestAdmission::ObsoleteGeneration
                | MediaPreviewRequestAdmission::WorkerUnavailable => break,
            }
        }
        // `plan.resident_guards` intentionally stays alive until every
        // admission above either transferred into Broker ownership or stopped.
        scheduled
    }

    /// Maintain and inspect the bounded directional media window used by playback prefetch.
    ///
    /// This does not claim that a Viewer output is presented. During Priming it
    /// admits missing work only after the current demand is consumed. Before
    /// that point it observes already-resident future payloads without starting
    /// work ahead of the current picture or its execution generation. It reports only
    /// whether immediate future frames have media payloads and how much of the
    /// media-bearing prefix was resident at this observation; the Playback
    /// Engine separately requires current-frame presentation before releasing
    /// its clock anchor.
    pub(super) fn playback_video_preroll_readiness(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
    ) -> Option<PreviewVideoPreroll> {
        self.synchronize_visual_program_authoring_session(snapshot);
        let transport = snapshot.transport();
        if !transport.is_priming() {
            return None;
        }
        let authoring = snapshot.authoring()?;
        let sequence = authoring.active_sequence()?;
        let current_frame = transport.current_frame().max(0);
        let end_frame = authoring.last_content_frame()?.max(0);
        let playback_direction = transport.playback_direction();
        let at_terminal_boundary = match playback_direction {
            PreviewPlaybackDirection::Forward => current_frame >= end_frame,
            PreviewPlaybackDirection::Reverse => current_frame == 0,
        };
        if at_terminal_boundary {
            return Some(PreviewVideoPreroll {
                ready_media_frames: 0,
                preservable_media_frames: 0,
                bounded_cold_activation_ready: true,
                bounded_cold_activation_frame: None,
            });
        }
        let (generation_key, width, height, _) =
            self.resolve_preview_generation_contract(snapshot, authoring, sequence).ok()?;
        let color_context = sequence
            .settings
            .root_program_color_context(authoring.color_environment())
            .ok()?;
        let window = media_preview_forward_prefetch_window_frames(sequence.settings.frame_rate)?;
        // Preroll can precede the first Viewer request after a transport
        // change. Bind its generation before reserving the prefix, or that
        // first request will cancel its own in-flight decoder open.
        if !self.execution.borrow().is_current_generation_key(&generation_key) {
            self.activate_preview_generation(generation_key);
        }
        let preroll_window = window.min(MEDIA_PREVIEW_PREROLL_MEDIA_FRAMES);
        let worker_queue = self.jobs.diagnostics();
        let prefetch_pressure = worker_queue
            .queued_prefetch_jobs
            .saturating_add(worker_queue.in_flight_prefetch_jobs);
        let can_admit = transport.allows_future_media_admission(Instant::now());
        // Resolve and, when already resident, retain the farther distinct
        // source before the near-prefix plan obtains its guards. Under a
        // saturated native surface grant the opposite order can let the one
        // missing near frame evict the just-completed cold activation, causing
        // both owners to chase the same last capacity unit forever.
        let observed_cold_activation = self.observe_bounded_cold_activation(
            snapshot,
            proxy_demands,
            sequence,
            current_frame,
            width,
            height,
            color_context.clone(),
        );
        let cold_activation = match observed_cold_activation {
            Some(readiness) if readiness.bounded_cold_activation_ready || !can_admit => readiness,
            // A resource trim releases the decoded payload while deliberately
            // retaining the immutable activation memo and worker affinity.
            // Reacquire Broker/Frame Store ownership for that known target
            // before the near-prefix admission can consume the bounded
            // Priming slots.
            Some(_) | None => self.schedule_media_prefetches_with_priming_current(
                snapshot,
                proxy_demands,
                sequence,
                current_frame,
                width,
                height,
                true,
            ),
        };
        let plan = self.plan_future_media_prefix(
            snapshot,
            proxy_demands,
            sequence,
            current_frame,
            playback_direction,
            preroll_window,
            Some(match playback_direction {
                PreviewPlaybackDirection::Forward => end_frame,
                PreviewPlaybackDirection::Reverse => 0,
            }),
            Resolution { width, height },
            color_context.clone(),
            if can_admit {
                preroll_window.saturating_sub(prefetch_pressure)
            } else {
                0
            },
        );
        let ready_media_frames = plan.ready_media_frames;
        let preservable_media_frames = plan.preservable_media_frames;
        let preroll_deadline_at = transport.priming_work_deadline();
        if can_admit {
            self.admit_future_media_prefix(plan, preroll_deadline_at, playback_direction);
        }
        Some(PreviewVideoPreroll {
            ready_media_frames,
            preservable_media_frames,
            bounded_cold_activation_ready: cold_activation.bounded_cold_activation_ready,
            bounded_cold_activation_frame: cold_activation.bounded_cold_activation_frame,
        })
    }

    pub(super) fn preview_decode_adaptive_hints(
        &self,
        access_mode: PreviewDecodeAccessMode,
        key: &MediaPreviewKey,
    ) -> PreviewDecodeAdaptiveHints {
        if access_mode != PreviewDecodeAccessMode::ScrubCursor {
            return PreviewDecodeAdaptiveHints::default();
        }
        let hints = self.scrub_adaptation.borrow_mut().observe_request(
            key.asset_id,
            key.source_sample().time(),
            Instant::now(),
        );
        match hints.scrub_class {
            PreviewScrubAdaptiveClass::Normal => {
                bump(&self.metrics.scrub_adaptive_normal_requests);
            }
            PreviewScrubAdaptiveClass::HotRegion => {
                bump(&self.metrics.scrub_adaptive_hot_region_requests);
            }
            PreviewScrubAdaptiveClass::SlowLatency => {
                bump(&self.metrics.scrub_adaptive_slow_latency_requests);
            }
            PreviewScrubAdaptiveClass::Recovery => {
                bump(&self.metrics.scrub_adaptive_recovery_requests);
            }
        }
        hints
    }

    // Foreground and speculative requests must agree on the decoder contract.
    // A device selector alone can split one stream across two codec sessions,
    // even when both requests ultimately produce CPU-addressable pixels.
    fn plan_media_request(
        &self,
        key: MediaPreviewKey,
        access_mode: PreviewDecodeAccessMode,
        cpu_working_required: bool,
    ) -> PlannedMediaRequest {
        let (hardware_decode_request, hardware_decode_device_selector) =
            if cpu_working_required || self.viewer_cpu_fallback_active.get() {
                (PreviewHardwareDecodeRequest::Auto, None)
            } else {
                (
                    self.hardware_decode_request_for_key(access_mode, &key),
                    self.hardware_decode_device_selector_for_access_mode(access_mode),
                )
            };
        PlannedMediaRequest {
            reservation: media_preview_residency_reservation(&key, hardware_decode_request),
            key,
            hardware_decode_request,
            hardware_decode_device_selector,
        }
    }

    #[cfg(test)]
    pub(super) fn request_media_preview(
        &self,
        key: MediaPreviewKey,
        intent: MediaPreviewRequestIntent,
        access_mode: PreviewDecodeAccessMode,
        playback_current_deadline_at: Option<Instant>,
        demand_identity: Option<mondrian_playback::FrameDemandIdentity>,
        adaptive_hints: PreviewDecodeAdaptiveHints,
    ) -> MediaPreviewRequestAdmission {
        self.admit_media_preview(
            key,
            PreviewMediaWorkPolicy {
                intent,
                access_mode,
                deadline: playback_current_deadline_at,
                demand_identity,
                direction: adaptive_hints.playback_direction,
            },
            adaptive_hints,
            false,
        )
    }

    pub(super) fn admit_media_preview(
        &self,
        key: MediaPreviewKey,
        policy: PreviewMediaWorkPolicy,
        mut adaptive_hints: PreviewDecodeAdaptiveHints,
        cpu_working_required: bool,
    ) -> MediaPreviewRequestAdmission {
        let PreviewMediaWorkPolicy {
            intent,
            access_mode,
            deadline: playback_current_deadline_at,
            demand_identity,
            direction,
        } = policy;
        adaptive_hints.playback_direction = direction;
        if self.media_worker_health_failed() {
            return MediaPreviewRequestAdmission::WorkerUnavailable;
        }
        let priority = intent.priority();
        if priority == MediaPreviewRequestPriority::Prefetch
            && access_mode == PreviewDecodeAccessMode::PlaybackCursor
            && playback_current_deadline_at.is_some_and(|deadline| deadline <= Instant::now())
        {
            // Priming owns one immutable preparation horizon. Submitting work
            // after it expires gives the Broker an already-canceled payload
            // with no presentation authority, then invalidation can re-admit
            // the same payload forever. Terminate at admission instead.
            return MediaPreviewRequestAdmission::ExpiredPrerollDeadline;
        }
        if !self.decode_residency.admits(access_mode) {
            if priority == MediaPreviewRequestPriority::Current {
                // Register after the denied attempt, then recheck admission in
                // the poll seam. If the final acknowledgement raced this
                // store, the level check still publishes exactly one edge.
                self.decode_residency_waiting.set(Some(access_mode));
            }
            return MediaPreviewRequestAdmission::DeferredResidencyTransition;
        }
        if priority == MediaPreviewRequestPriority::Current
            && self.decode_residency_waiting.get() == Some(access_mode)
        {
            self.decode_residency_waiting.set(None);
            self.observed_decode_residency_retry_revision
                .set(self.decode_residency.actionable_retry_revision());
        }
        let generation = self.execution.borrow().generation();
        let is_current_playback = priority == MediaPreviewRequestPriority::Current
            && access_mode == PreviewDecodeAccessMode::PlaybackCursor;
        if is_current_playback {
            self.record_playback_current_deadline_budget(playback_deadline_remaining_us(
                playback_current_deadline_at,
            ));
        }
        let resource_scope =
            mondrian_playback::FrameWorkResourceScope::Media(intent.media_work_intent());
        let PlannedMediaRequest {
            key,
            reservation,
            hardware_decode_request,
            hardware_decode_device_selector,
        } = self.plan_media_request(key, access_mode, cpu_working_required);
        let mut job = MediaPreviewJob {
            key: key.clone(),
            generation,
            priority,
            access_mode,
            adaptive_hints,
            hardware_decode_request,
            hardware_decode_device_selector,
            enqueued_at: Instant::now(),
            deadline_at: if access_mode == PreviewDecodeAccessMode::PlaybackCursor {
                playback_current_deadline_at
            } else {
                None
            },
            demand_identity,
            execution_id: None,
            residency_work: None,
        };
        if let Some(submission) = self.scheduler.bind_existing_job(&job, resource_scope) {
            if priority == MediaPreviewRequestPriority::Current && submission.reused_existing_work()
            {
                // Register after the atomic rebind. The poll seam uses an
                // exact level predicate, so owner settlement racing this
                // store cannot lose the retry edge.
                self.media_existing_work_waiters.borrow_mut().insert(
                    key.clone(),
                    MediaPreviewExistingWorkBinding {
                        generation,
                        access_mode,
                        resource_scope,
                        demand_identity,
                    },
                );
                bump(&self.media_retry_waiter_registrations);
            }
            return self.media_request_admission_from_submission(
                &key,
                generation,
                priority,
                access_mode,
                submission,
            );
        }
        if is_current_playback
            && self.playback_sustained_pressure_active()
            && self.playback_realtime_work_pending()
            && !self.scheduler.has_pending_key(&key)
        {
            // An exact-key owner must continue below: it can either rebind
            // with the same physical scope or replace/preempt an incompatible
            // speculative scope using a Current reservation. Deferring that
            // case strands the sole Current demand behind its own prefetch,
            // with no pending Current owner or future retry edge.
            self.record_playback_current_sustained_pressure_skip();
            if self
                .media_execution_pressure_waiters
                .borrow_mut()
                .insert(key.clone(), generation)
                .is_none()
            {
                bump(&self.media_retry_waiter_registrations);
            }
            tracing::trace!(
                asset_id = %key.asset_id,
                source_sample = ?key.source_sample(),
                "viewer preview skipped new current playback decode while sustained pressure recovery has other realtime work pending"
            );
            // Close the registration/settlement race. If the last realtime
            // owner completed after the predicate above but before this store,
            // the level check publishes the retry immediately.
            self.publish_media_retry_if_actionable();
            return MediaPreviewRequestAdmission::DeferredExecutionPressure;
        }
        let residency_work = match self.reserve_media_work_for_request(&key, intent, reservation) {
            MediaWorkReservationOutcome::Reserved(lease) => lease,
            MediaWorkReservationOutcome::AlreadyResident => {
                return MediaPreviewRequestAdmission::AlreadyResident;
            }
            MediaWorkReservationOutcome::DeferredAggregatePressure => {
                if priority == MediaPreviewRequestPriority::Current {
                    self.media_aggregate_capacity_waiting.set(true);
                }
                return MediaPreviewRequestAdmission::DeferredAggregateCapacity;
            }
            MediaWorkReservationOutcome::BlockedCurrentDemand => {
                return MediaPreviewRequestAdmission::BlockedCurrentDemand;
            }
            MediaWorkReservationOutcome::BlockedAggregateCapacity => {
                return MediaPreviewRequestAdmission::BlockedAggregateCapacity;
            }
            MediaWorkReservationOutcome::InvalidMediaIdentity => {
                return MediaPreviewRequestAdmission::InvalidMediaIdentity;
            }
        };
        job.residency_work = Some(residency_work);
        let source = key.decode.source();
        let worker_affinity = match (access_mode, intent) {
            (PreviewDecodeAccessMode::PlaybackCursor, _) => Some(
                self.future_media_window
                    .borrow_mut()
                    .playback_worker_affinity(source, self.decode_worker_count),
            ),
            (
                PreviewDecodeAccessMode::RandomAccessStillFrame,
                MediaPreviewRequestIntent::Current(demand),
            ) if cpu_working_required => {
                self.still_affinity.borrow_mut().lane(demand, source, self.decode_worker_count)
            }
            _ => None,
        };
        let submission = self.scheduler.submit_job(job, resource_scope, worker_affinity);
        self.media_request_admission_from_submission(
            &key,
            generation,
            priority,
            access_mode,
            submission,
        )
    }

    fn media_request_admission_from_submission(
        &self,
        key: &MediaPreviewKey,
        generation: u64,
        priority: MediaPreviewRequestPriority,
        access_mode: PreviewDecodeAccessMode,
        submission: MediaPreviewRequestStatus,
    ) -> MediaPreviewRequestAdmission {
        if priority == MediaPreviewRequestPriority::Current
            && access_mode == PreviewDecodeAccessMode::PlaybackCursor
            && matches!(
                submission,
                MediaPreviewRequestStatus::Scheduled { .. }
                    | MediaPreviewRequestStatus::UpdatedQueued { .. }
                    | MediaPreviewRequestStatus::ReusedInFlight
            )
        {
            bump(&self.metrics.playback_current_decode_decisions);
        }
        match submission {
            MediaPreviewRequestStatus::Scheduled { evicted_prefetch, evicted_still } => {
                tracing::debug!(
                    asset_id = %key.asset_id,
                    path = %key.decode.source().path().display(),
                    source_sample = ?key.source_sample(),
                    representation = ?key.decode.representation(),
                    generation, ?priority, ?access_mode,
                    "admitted Preview media request"
                );
                bump(&self.metrics.enqueued_jobs);
                if evicted_prefetch.is_some() {
                    bump(&self.metrics.queue_evicted_prefetch_jobs);
                    bump(&self.metrics.queue_canceled_jobs);
                }
                if evicted_still.is_some() {
                    bump(&self.metrics.queue_evicted_still_jobs);
                    bump(&self.metrics.queue_canceled_jobs);
                }
                MediaPreviewRequestAdmission::Scheduled
            }
            MediaPreviewRequestStatus::UpdatedQueued {
                priority_promoted,
                access_mode_changed: _,
                generation_changed: _,
            } => {
                if priority_promoted {
                    bump(&self.metrics.queue_promoted_current_jobs);
                }
                MediaPreviewRequestAdmission::ExistingWork
            }
            MediaPreviewRequestStatus::ReusedInFlight => MediaPreviewRequestAdmission::ExistingWork,
            #[cfg(test)]
            MediaPreviewRequestStatus::AlreadyPending { .. } => {
                MediaPreviewRequestAdmission::ExistingWork
            }
            MediaPreviewRequestStatus::DroppedObsoleteGeneration => {
                tracing::debug!(
                    asset_id = %key.asset_id,
                    source_sample = ?key.source_sample(),
                    generation,
                    "viewer preview request generation was already obsolete"
                );
                MediaPreviewRequestAdmission::ObsoleteGeneration
            }
            MediaPreviewRequestStatus::DroppedBackpressure => {
                bump(&self.metrics.queue_full_drops);
                tracing::trace!(
                    asset_id = %key.asset_id,
                    source_sample = ?key.source_sample(),
                    "viewer preview request dropped by backpressure"
                );
                if self.scheduler.diagnostics().pending_requests > 0 {
                    MediaPreviewRequestAdmission::DeferredExecutionPressure
                } else {
                    tracing::error!(
                        asset_id = %key.asset_id,
                        source_sample = ?key.source_sample(),
                        "Broker reported capacity pressure without a pending retry owner"
                    );
                    MediaPreviewRequestAdmission::InvalidScheduling
                }
            }
            MediaPreviewRequestStatus::DroppedInvalidAccessMode => {
                bump(&self.metrics.queue_invalid_access_mode_drops);
                tracing::warn!(
                    asset_id = %key.asset_id,
                    source_sample = ?key.source_sample(),
                    priority = ?priority,
                    access_mode = access_mode.as_str(),
                    "viewer preview request dropped because priority/access-mode pair is invalid"
                );
                MediaPreviewRequestAdmission::InvalidScheduling
            }
            MediaPreviewRequestStatus::Closed => {
                bump(&self.metrics.worker_disconnected_drops);
                tracing::debug!("viewer preview worker unavailable");
                MediaPreviewRequestAdmission::WorkerUnavailable
            }
        }
    }

    fn reserve_media_work_for_request(
        &self,
        key: &MediaPreviewKey,
        intent: MediaPreviewRequestIntent,
        reservation: MediaPreviewResidencyReservation,
    ) -> MediaWorkReservationOutcome {
        let priority = intent.priority();
        loop {
            let admission = self.frame_store.borrow_mut().reserve_media_work(
                key,
                intent.media_work_intent(),
                reservation.cpu_bytes,
                reservation.decoder_resource_units,
            );
            match admission {
                Ok(crate::app::preview_frame_store::MediaWorkReservationAdmission::Reserved(
                    lease,
                )) => {
                    return MediaWorkReservationOutcome::Reserved(lease);
                }
                Ok(crate::app::preview_frame_store::MediaWorkReservationAdmission::AlreadyResident) => {
                    return MediaWorkReservationOutcome::AlreadyResident;
                }
                Ok(
                    crate::app::preview_frame_store::MediaWorkReservationAdmission::RejectedAggregateCapacity,
                ) if priority == MediaPreviewRequestPriority::Current =>
                {
                    if let Some(preempted) = self.scheduler.cancel_one_queued_prefetch() {
                        bump(&self.metrics.queue_evicted_prefetch_jobs);
                        bump(&self.metrics.queue_canceled_jobs);
                        tracing::trace!(
                            asset_id = %preempted.asset_id,
                            source_sample = ?preempted.source_sample(),
                            "current Preview work reclaimed one queued Prefetch residency reservation"
                        );
                        continue;
                    }
                    let preemption_requested =
                        self.scheduler.request_one_in_flight_prefetch_preemption();
                    if preemption_requested {
                        tracing::trace!(
                            asset_id = %key.asset_id,
                            source_sample = ?key.source_sample(),
                            "current Preview work requested one in-flight Prefetch cooperative preemption"
                        );
                    }
                    // The in-flight payload still owns its physical lease.
                    // Completion notification will trigger the one typed retry
                    // after the worker actually releases that capacity.
                    return if aggregate_pressure_has_observable_retry_owner(
                        preemption_requested,
                        self.scheduler.diagnostics(),
                        self.jobs.diagnostics(),
                    ) {
                        MediaWorkReservationOutcome::DeferredAggregatePressure
                    } else {
                        MediaWorkReservationOutcome::BlockedAggregateCapacity
                    };
                }
                Ok(
                    crate::app::preview_frame_store::MediaWorkReservationAdmission::RejectedAggregateCapacity,
                ) => {
                    return MediaWorkReservationOutcome::DeferredAggregatePressure;
                }
                Ok(
                    crate::app::preview_frame_store::MediaWorkReservationAdmission::RejectedCurrentDemandGrant,
                ) => {
                    return MediaWorkReservationOutcome::BlockedCurrentDemand;
                }
                Err(
                    crate::app::preview_frame_store::MediaWorkReservationAdapterError::UnstableMediaIdentity,
                ) => {
                    return MediaWorkReservationOutcome::InvalidMediaIdentity;
                }
            }
        }
    }
}

fn future_media_frame_sources_match(
    plan: &CachedFutureMediaFrame,
    source_observations: &mut FutureMediaSourceObservationMemo,
) -> bool {
    match plan {
        CachedFutureMediaFrame::Complete(requests) => requests.iter().all(|request| {
            let source = request.key.decode.source();
            let observed = source_observations.observe(source.path());
            observed.authorizes_reuse() && observed == source.fingerprint()
        }),
        CachedFutureMediaFrame::Unavailable => false,
    }
}

fn media_preview_cold_activation_lookahead_frames(frame_rate: mondrian_core::Rational) -> i64 {
    let fps = frame_rate.to_f64();
    if !fps.is_finite() || fps <= 0.0 {
        return 0;
    }
    (((MEDIA_PREVIEW_COLD_ACTIVATION_LOOKAHEAD_US as f64 / 1_000_000.0) * fps).ceil() as i64)
        .clamp(1, MEDIA_PREVIEW_COLD_ACTIVATION_MAX_FRAMES)
}
