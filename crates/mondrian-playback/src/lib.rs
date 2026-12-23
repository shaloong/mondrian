//! Headless realtime playback state, clock, and frame-delivery policy.
//!
//! This crate owns transport semantics but deliberately knows nothing about UI,
//! codecs, GPU resources, audio devices, or concrete timeline models.

use mondrian_core::{
    AudioSampleLoop, AudioSamplePosition, AudioSampleRate, AudioSampleRounding, FramePosition,
    Rational, SequenceId, TimelineTime,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;

mod native_audio_control_hold;
use native_audio_control_hold::NativeAudioControlHold;
pub use native_audio_control_hold::NativeAudioControlHoldTicket;
mod evidence;
pub use evidence::*;
mod cancellation_evidence;
pub use cancellation_evidence::*;
mod frame_work;
pub use frame_work::*;
mod frame_store;
pub use frame_store::*;
mod runtime_clock;
pub use runtime_clock::*;
mod work_broker;
pub use work_broker::*;
mod transport_rate;
pub use transport_rate::*;

/// Monotonically increasing runtime timestamp relative to an arbitrary origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonotonicTimestamp(Duration);

impl MonotonicTimestamp {
    /// Timestamp at the chosen runtime origin.
    pub const ZERO: Self = Self(Duration::ZERO);

    /// Construct a timestamp from its duration since the runtime origin.
    pub const fn from_duration(value: Duration) -> Self {
        Self(value)
    }

    /// Return the duration since the runtime origin.
    pub const fn duration_since_origin(self) -> Duration {
        self.0
    }

    /// Add a runtime duration and fail closed if it exceeds the clock domain.
    pub fn checked_add(self, duration: Duration) -> Result<Self, PlaybackError> {
        self.0
            .checked_add(duration)
            .map(Self)
            .ok_or(PlaybackError::TransportArithmeticOverflow)
    }

    /// Add a bounded runtime duration for explicitly saturating diagnostics or budgets.
    ///
    /// Transport and presentation authority must use [`Self::checked_add`].
    pub fn saturating_add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(duration))
    }

    fn checked_elapsed_since(self, earlier: Self) -> Result<Duration, PlaybackError> {
        self.0.checked_sub(earlier.0).ok_or(PlaybackError::NonMonotonicTimestamp)
    }
}

/// Identity of one contiguous playback run within a process-local transport.
///
/// Independent transports can have identical revision, quality and frame
/// coordinates. Their terminal deliveries and preparation work must still
/// carry different authority. Transactional clones retain the same identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlaybackEpoch {
    transport: u64,
    revision: u64,
}

impl PlaybackEpoch {
    fn initial() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_TRANSPORT: AtomicU64 = AtomicU64::new(1);
        let transport = NEXT_TRANSPORT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .expect("playback transport identity space exhausted");
        Self { transport, revision: 0 }
    }

    /// Return the transport-local revision used by diagnostic reports.
    pub const fn get(self) -> u64 {
        self.revision
    }

    #[cfg(test)]
    const fn fixture(revision: u64) -> Self {
        Self { transport: 0, revision }
    }
}

/// Immutable timeline facts applied atomically with a transport transition.
///
/// Keeping identity, semantic revision, evaluation grid, and content boundary
/// together prevents App Adapters from exposing a transient reset between one
/// user intent and its resulting play or seek state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackTimelineBinding {
    sequence_id: Option<SequenceId>,
    timeline_revision: u64,
    time_base: Rational,
    end_frame: i64,
}

impl PlaybackTimelineBinding {
    /// Create a validated binding for one Sequence revision.
    pub fn new(
        sequence_id: Option<SequenceId>,
        timeline_revision: u64,
        time_base: Rational,
        end_frame: i64,
    ) -> Result<Self, PlaybackError> {
        validate_time_base(time_base)?;
        if end_frame < 0 {
            return Err(PlaybackError::InvalidTimelineExtent);
        }
        Ok(Self {
            sequence_id,
            timeline_revision,
            time_base,
            end_frame,
        })
    }

    fn validate_position(self, position: FramePosition) -> Result<(), PlaybackError> {
        validate_time_base(position.time_base)?;
        if position.frame < 0 {
            return Err(PlaybackError::NegativeTimelinePosition);
        }
        if position.time_base != self.time_base {
            return Err(PlaybackError::MismatchedTimelineTimeBase);
        }
        Ok(())
    }
}

/// Identity of one current-frame demand inside a Playback Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameDemandSequence(u64);

impl FrameDemandSequence {
    /// Return the stable numeric value used by reports and adapters.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Stable identity that preview adapters carry without interpreting playback policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameDemandIdentity {
    /// Playback Session identity.
    pub epoch: PlaybackEpoch,
    /// Runtime quality-policy revision.
    pub quality_revision: u64,
    /// Demand sequence within the Playback Engine lifetime.
    pub sequence: FrameDemandSequence,
    /// Exact timeline frame requested by the demand.
    pub target_frame: i64,
}

/// Lifecycle class of one authoritative frame demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FrameDemandKind {
    /// Realtime playback demand carrying a bounded presentation deadline.
    ///
    /// The Engine derives each demand's deadline from the video phase budget
    /// and the successor frame boundary; late deliveries beyond the bounded
    /// grace are rejected without publication.
    TimedPlayback,
    /// Persisted still presentation demand without a realtime deadline.
    ///
    /// The final presentable frame must eventually appear and hold until the
    /// demand is superseded by a seek, play, stop, or project mutation. It is
    /// never dropped for queue lateness and may resolve from the
    /// decoded-frame cache. Paused, stopped, and ended transports all hold a
    /// still obligation; ended transport specifically retires its timed
    /// playback demand and atomically adopts a still demand for the final
    /// presentable frame.
    PersistentStill,
}

/// Authoritative current-frame request emitted by the Playback Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDemand {
    /// Lifecycle class of this demand.
    pub kind: FrameDemandKind,
    /// Playback Session identity.
    pub epoch: PlaybackEpoch,
    /// Runtime quality-policy revision.
    pub quality_revision: u64,
    /// Monotonic sequence unique within the Engine lifetime.
    pub sequence: FrameDemandSequence,
    /// Active sequence, when a project timeline is configured.
    pub sequence_id: Option<SequenceId>,
    /// Timeline semantic revision.
    pub timeline_revision: u64,
    /// Exact target timeline position.
    pub target: FramePosition,
    /// Latest useful presentation time for realtime work, or `None` for a
    /// paused current-frame presentation that remains useful until superseded.
    pub deadline: Option<MonotonicTimestamp>,
    /// Bounded nanoseconds after `deadline` at which a running delivery is
    /// still presented as [`FrameDeliveryKind::Degraded`].
    pub late_presentation_grace_ns: u64,
    /// Runtime-only spatial quality selected by recovery policy.
    pub preview_scale: PreviewResolutionScale,
}

impl FrameDemand {
    /// Project the request to the opaque identity carried through preview adapters.
    pub const fn identity(self) -> FrameDemandIdentity {
        FrameDemandIdentity {
            epoch: self.epoch,
            quality_revision: self.quality_revision,
            sequence: self.sequence,
            target_frame: self.target.frame,
        }
    }
}

/// Allowed on-time presentation result carried by a Frame Presentation Ticket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FramePresentationQuality {
    /// Exact requested quality was presented.
    #[default]
    Ready,
    /// An explicitly allowed degraded path was presented.
    Degraded,
}

/// Opaque authority for one Presentation Adapter to finish a Frame Demand.
///
/// The ticket keeps identity, deadline, and allowed quality together so Window,
/// CPU, and headless Adapters cannot independently reinterpret timing policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePresentationTicket {
    identity: FrameDemandIdentity,
    deadline: Option<MonotonicTimestamp>,
    quality: FramePresentationQuality,
    late_presentation_grace_ns: u64,
}

impl FramePresentationTicket {
    /// Create the presentation authority carried by an active demand.
    pub const fn for_demand(demand: FrameDemand, quality: FramePresentationQuality) -> Self {
        Self {
            identity: demand.identity(),
            deadline: demand.deadline,
            quality,
            late_presentation_grace_ns: demand.late_presentation_grace_ns,
        }
    }

    /// Return the exact demand identity protected by this ticket.
    pub const fn identity(self) -> FrameDemandIdentity {
        self.identity
    }

    /// Return the authoritative presentation deadline.
    pub const fn deadline(self) -> Option<MonotonicTimestamp> {
        self.deadline
    }

    /// Classify a prospective completion without consuming Engine authority.
    ///
    /// Presentation adapters use this pure preflight before publishing an
    /// output. The same `completed_at` must then be passed to [`Self::complete_at`]
    /// after publication succeeds.
    pub fn delivery_kind_at(self, completed_at: MonotonicTimestamp) -> FrameDeliveryKind {
        let Some(deadline) = self.deadline else {
            return match self.quality {
                FramePresentationQuality::Ready => FrameDeliveryKind::Ready,
                FramePresentationQuality::Degraded => FrameDeliveryKind::Degraded,
            };
        };
        if completed_at < deadline {
            return match self.quality {
                FramePresentationQuality::Ready => FrameDeliveryKind::Ready,
                FramePresentationQuality::Degraded => FrameDeliveryKind::Degraded,
            };
        }
        let grace_end = if self.late_presentation_grace_ns == 0 {
            deadline
        } else {
            deadline
                .checked_add(Duration::from_nanos(self.late_presentation_grace_ns))
                .unwrap_or(deadline)
        };
        if completed_at <= grace_end {
            FrameDeliveryKind::Degraded
        } else {
            FrameDeliveryKind::Late
        }
    }

    /// Classify real presentation completion against the demand deadline.
    pub fn complete_at(self, completed_at: MonotonicTimestamp) -> FrameDelivery {
        FrameDeliveryCandidate::for_demand(self.identity, self.delivery_kind_at(completed_at))
            .complete_at(completed_at)
    }
}

/// Authoritative elapsed-media-time source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClockMaster {
    /// Device-consumed audio sample position with explicit observation quality.
    AudioDevice,
    /// Runtime monotonic time anchored to exact timeline time.
    Synthetic,
}

/// Why the Playback Engine requires its coordinator to wake next.
///
/// Adapters may use the reason to select a platform wait primitive, but cannot
/// reinterpret or extend the accompanying duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackWakeReason {
    /// Startup preroll reached its bounded fallback deadline.
    PrimingDeadline,
    /// The current Frame Demand reaches its final useful presentation time.
    PresentationDeadline,
    /// The authoritative media phase reaches the next exact video-frame boundary.
    FrameBoundary,
    /// Bounded fallback poll for a newly published Audio Device observation.
    AudioDevicePoll,
    /// Bounded observation of the exact retired native-audio callback token.
    NativeAudioOutputQuiescence,
}

/// Exact next-wake obligation emitted by the Playback Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackWake {
    after: Duration,
    reason: PlaybackWakeReason,
}

impl PlaybackWake {
    /// Remaining monotonic duration before the required wake.
    pub const fn after(self) -> Duration {
        self.after
    }

    /// Authoritative reason for the wake.
    pub const fn reason(self) -> PlaybackWakeReason {
        self.reason
    }
}

/// Quality grade of one audio-device clock observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioClockObservationGrade {
    /// Callback-consumed samples corrected by CPAL's predicted playback delay.
    ///
    /// This is not an exact hardware playback-head position. Its uncertainty
    /// remains explicit because CPAL backends derive the prediction from
    /// different native queue and latency evidence.
    CallbackConsumptionEstimate,
}

/// Runtime state reported by an audio output Adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioDeviceClockState {
    /// The stream callback is active and its cumulative frame counter is usable.
    Running,
    /// The stream exists but its latest callback sample is temporarily too
    /// stale or uncertain to advance safely.
    Uncertain,
    /// The stream failed or no longer provides a usable monotonic observation.
    Unavailable,
}

/// Versioned audio-device sample observation consumed by the Playback Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioDeviceClockObservation {
    /// Playback Session identity at the Adapter observation seam.
    pub epoch: PlaybackEpoch,
    /// Concrete output-stream generation.
    pub stream_generation: u64,
    /// Device callback sample rate; it must equal `media_anchor.rate()`.
    pub sample_rate: u32,
    /// Cumulative output frames consumed by callbacks in this stream generation.
    pub consumed_frames: u64,
    /// Exact output-sample position queued at callback-consumption frame zero.
    pub media_anchor: AudioSamplePosition,
    /// Engine-relative monotonic observation time.
    pub observed_at: MonotonicTimestamp,
    /// Observation quality; never infer exact hardware position from this value.
    pub grade: AudioClockObservationGrade,
    /// Estimated output latency in device frames.
    pub estimated_latency_frames: u32,
    /// Upper-bound uncertainty in device frames.
    pub uncertainty_frames: u32,
    /// Signed offset between the device position and its correlated monotonic
    /// time. The absolute origin is backend-specific and only changes within
    /// the same stream are comparable.
    pub clock_offset_ns: Option<i64>,
    /// Cumulative callback frames rendered as silence because PCM was unavailable.
    pub underrun_frames: u64,
    /// Current output stream state.
    pub state: AudioDeviceClockState,
}

/// User-visible transport condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransportState {
    /// No clock is running and position is at the stop anchor.
    Stopped,
    /// Position is stable and exact still-frame work may run.
    Paused,
    /// Minimum audio/video readiness is being acquired with a bounded deadline.
    Priming,
    /// The Clock Master advances continuously.
    Playing,
    /// The clock continues while speculative work is suppressed and temporary
    /// preview-resolution recovery may be active.
    Recovering,
    /// Play intent is retained at an exact frozen phase while native audio is blocked.
    /// No startup deadline, tick or ordinary device observation releases this wait.
    HoldingForNativeAudioControl,
    /// The final content frame was reached.
    Ended,
    /// A correctness or required-capability condition forbids playback.
    Blocked,
}

/// Runtime-only preview resolution selected by recovery policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewResolutionScale {
    /// Full requested Viewer extent.
    Full,
    /// Half width and height.
    Half,
    /// Quarter width and height.
    Quarter,
}

impl PreviewResolutionScale {
    /// Integer divisor applied to each Viewer dimension by preview Adapters.
    pub const fn dimension_divisor(self) -> u32 {
        match self {
            Self::Full => 1,
            Self::Half => 2,
            Self::Quarter => 4,
        }
    }

    fn lower(self) -> Self {
        match self {
            Self::Full => Self::Half,
            Self::Half | Self::Quarter => Self::Quarter,
        }
    }
}

/// Stable reason a Frame Delivery did not produce an on-time current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameDeliveryKind {
    /// Correct current frame completed before its deadline.
    Ready,
    /// Correct frame completed after its deadline.
    Late,
    /// A previous frame may remain visible but is not current readiness.
    StaleAvailable,
    /// Explicitly permitted temporary degradation was executed.
    Degraded,
    /// Correctness or capability policy forbids presentation.
    Blocked,
    /// Work was superseded or cooperatively canceled.
    Canceled,
    /// Execution failed without a policy blocker.
    Failed,
}

/// Timestamp-free candidate for a non-presentation terminal outcome.
///
/// Presentation Adapters normally use [`FramePresentationTicket::complete_at`].
/// Decode failure, cancellation, and policy paths first construct this value,
/// then bind the one real terminal completion timestamp with [`Self::complete_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDeliveryCandidate {
    identity: FrameDemandIdentity,
    kind: FrameDeliveryKind,
}

/// Media lookahead observed by the Preview Adapter during startup.
///
/// `preservable_media_frames` is the complete immediate future media-bearing
/// prefix that the Adapter proves can coexist within its physical resource and
/// work-admission grants. `ready_media_frames` is the prefix of those frames
/// whose complete required media closures are already resident. The Engine
/// combines this observation with actual current-frame presentation and the
/// Adapter's exact immediate-successor presentation readiness; no individual
/// signal can start the clock alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPrerollObservation {
    /// Exact current-frame demand whose future lookahead was inspected.
    pub demand: FrameDemandIdentity,
    /// Consecutive future media frames ready for presentation preparation.
    pub ready_media_frames: usize,
    /// Complete future media-bearing prefix that can be preserved concurrently.
    pub preservable_media_frames: usize,
    /// Whether the next distinct physical source within the bounded cold-open
    /// horizon is already resident, or no such activation exists.
    pub bounded_cold_activation_ready: bool,
    /// Disposition of the exact immediate successor for this transport coordinate.
    pub presentation_successor: VideoPrerollSuccessor,
}

/// Work readiness does not confer current-frame presentation authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPrerollSuccessor {
    /// The Adapter has not reached a terminal observation.
    Pending,
    /// The exact successor is physically prepared, or no successor exists.
    Ready,
    /// The successor cannot supply a picture within the original work horizon.
    Unavailable,
}

impl FrameDeliveryCandidate {
    /// Build a timestamp-free terminal candidate for an exact demand identity.
    pub const fn for_demand(identity: FrameDemandIdentity, kind: FrameDeliveryKind) -> Self {
        Self { identity, kind }
    }

    /// Recover the demand identity carried through the Adapter.
    pub const fn identity(self) -> FrameDemandIdentity {
        self.identity
    }

    /// Return the proposed terminal outcome.
    pub const fn kind(self) -> FrameDeliveryKind {
        self.kind
    }

    /// Bind the unique terminal completion timestamp.
    pub const fn complete_at(self, completed_at: MonotonicTimestamp) -> FrameDelivery {
        FrameDelivery {
            identity: self.identity,
            kind: self.kind,
            completed_at,
        }
    }
}

/// Terminal observation for a frame requested by the Playback Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDelivery {
    identity: FrameDemandIdentity,
    kind: FrameDeliveryKind,
    completed_at: MonotonicTimestamp,
}

impl FrameDelivery {
    /// Recover the demand identity carried through the Adapter.
    pub const fn identity(self) -> FrameDemandIdentity {
        self.identity
    }

    /// Return the terminal outcome classified at completion.
    pub const fn kind(self) -> FrameDeliveryKind {
        self.kind
    }

    /// Return the one timestamp at which this terminal outcome completed.
    pub const fn completed_at(self) -> MonotonicTimestamp {
        self.completed_at
    }
}

/// Exact active Clock Master phase observed at one delivery completion instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackClockPhaseObservation {
    epoch: PlaybackEpoch,
    master: ClockMaster,
    observed_at: MonotonicTimestamp,
    phase_ns: i128,
    uncertainty_ns: u128,
}

impl PlaybackClockPhaseObservation {
    /// Playback Session whose Clock Master produced this phase.
    pub const fn epoch(self) -> PlaybackEpoch {
        self.epoch
    }

    /// Clock Master that produced this phase.
    pub const fn master(self) -> ClockMaster {
        self.master
    }

    /// Exact monotonic instant shared with the terminal delivery.
    pub const fn observed_at(self) -> MonotonicTimestamp {
        self.observed_at
    }

    /// Engine-authoritative phase on its checked floor-nanosecond grid.
    pub const fn phase_ns(self) -> i128 {
        self.phase_ns
    }

    /// Conservative upper-bound phase uncertainty.
    pub const fn uncertainty_ns(self) -> u128 {
        self.uncertainty_ns
    }
}

/// Engine-authenticated result of applying one terminal Frame Delivery.
///
/// The fields are private and the value is intentionally neither `Clone` nor
/// `Copy`: only the Playback Engine can bind acceptance, post-commit state,
/// exact target, and Clock phase into one evidence-bearing application.
#[derive(Debug)]
pub struct FrameDeliveryApplication {
    delivery: FrameDelivery,
    accepted: bool,
    transport_state_before: TransportState,
    snapshot: PlaybackSnapshot,
    demand: Option<FrameDemand>,
    clock_phase: Option<PlaybackClockPhaseObservation>,
    presentation_reference_ns: Option<i128>,
}

impl FrameDeliveryApplication {
    /// Terminal delivery submitted to the Engine.
    pub const fn delivery(&self) -> FrameDelivery {
        self.delivery
    }

    /// Whether this delivery consumed current Engine authority.
    pub const fn accepted(&self) -> bool {
        self.accepted
    }

    /// Engine state immediately before this application attempt.
    pub const fn transport_state_before(&self) -> TransportState {
        self.transport_state_before
    }

    /// Authoritative state after the application attempt.
    pub const fn snapshot(&self) -> PlaybackSnapshot {
        self.snapshot
    }

    /// Exact demand consumed by this application, including its deadline.
    /// Rejected stale authority carries no current-demand evidence.
    pub const fn demand(&self) -> Option<FrameDemand> {
        self.demand
    }

    /// Clock phase at the same completion instant, when a Clock Master exists.
    pub const fn clock_phase(&self) -> Option<PlaybackClockPhaseObservation> {
        self.clock_phase
    }

    pub(crate) const fn presentation_reference_ns(&self) -> Option<i128> {
        self.presentation_reference_ns
    }
}

/// Versioned policy values that determine transport and recovery behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackPolicy {
    /// Maximum startup/seek wait before Synthetic Clock Master continues.
    pub priming_limit: Duration,
    /// Future media frames required before a presented current frame releases startup priming.
    pub minimum_video_preroll_frames: usize,
    /// Maximum number of recent current deliveries considered for pressure.
    pub pressure_window: usize,
    /// Late/failed deliveries in the window required to enter recovery.
    pub pressure_threshold: usize,
    /// Number of consecutive healthy deliveries required to raise one scale.
    pub healthy_deliveries_to_recover: usize,
    /// Maximum uncertainty accepted for callback-estimated Audio Device Master.
    pub max_audio_clock_uncertainty: Duration,
    /// Grace interval that preserves Audio Device Master across transient
    /// callback sampling uncertainty before Synthetic fallback.
    pub audio_clock_uncertainty_grace: Duration,
    /// Largest proven media phase error (absolute point error plus uncertainty)
    /// allowed when selecting a new audio stream.
    pub max_audio_handoff_phase_error: Duration,
    /// Largest proven Clock-Master-to-frame-start phase error accepted for a
    /// presentable running video delivery.
    ///
    /// The Engine derives each Frame Demand deadline from this budget as well
    /// as the successor frame boundary. Adapters therefore cannot report a
    /// delivery as timely after it has already exceeded the product's A/V
    /// phase contract.
    pub max_video_presentation_phase_error: Duration,
    /// Bounded additional lateness after the Frame Demand deadline at which a
    /// running delivery is still presented, classified as [`FrameDeliveryKind::Degraded`].
    ///
    /// Decode/composite jitter that crosses the exact deadline by less than
    /// this grace is displayed rather than dropped, keeping the picture
    /// advancing through ordinary hiccups. Deliveries beyond the grace window
    /// remain [`FrameDeliveryKind::Late`] and are rejected without publication.
    pub late_presentation_grace: Duration,
}

/// Largest immediate video lookahead a Playback Adapter may report for
/// bounded startup/seek priming.
pub const MAX_BOUNDED_VIDEO_PREROLL_FRAMES: usize = 16;

impl Default for PlaybackPolicy {
    fn default() -> Self {
        Self {
            priming_limit: Duration::from_millis(1_500),
            minimum_video_preroll_frames: MAX_BOUNDED_VIDEO_PREROLL_FRAMES,
            pressure_window: 12,
            pressure_threshold: 8,
            healthy_deliveries_to_recover: 60,
            max_audio_clock_uncertainty: Duration::from_millis(50),
            audio_clock_uncertainty_grace: Duration::from_secs(1),
            max_audio_handoff_phase_error: Duration::from_millis(20),
            max_video_presentation_phase_error: Duration::from_millis(20),
            late_presentation_grace: Duration::from_millis(16),
        }
    }
}

/// Result of the latest Synthetic-to-Audio Clock Master qualification attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioClockHandoffStatus {
    /// The stream phase was inside policy and Audio Device became authoritative.
    Accepted,
    /// The stream phase exceeded policy; Synthetic remains authoritative.
    PhaseRejected,
}

/// Structured phase evidence for a new audio stream generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioClockHandoffEvidence {
    /// Concrete stream generation being qualified.
    pub stream_generation: u64,
    /// Signed candidate-audio minus active Clock Master phase in nanoseconds.
    pub phase_error_ns: i64,
    /// Conservative upper-bound uncertainty of the candidate audio phase.
    pub uncertainty_ns: u128,
    /// Absolute phase error plus uncertainty used for qualification.
    pub proven_phase_error_ns: u128,
    /// Qualification result.
    pub status: AudioClockHandoffStatus,
}

/// Cause of the latest fail-closed transition away from Audio Device Clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioClockFallbackReason {
    /// The active playback rate cannot use realtime audio.
    UnsupportedRealtimeRate,
    /// The output adapter reported no usable device clock.
    DeviceUnavailable,
    /// Counter, stream, or media-anchor continuity was violated.
    StreamDiscontinuity,
    /// A temporarily uncertain stream exceeded its grace interval.
    UncertaintyGraceExpired,
    /// Reported observation uncertainty exceeded policy.
    UncertaintyLimitExceeded,
    /// A new stream could not join the active phase continuously.
    HandoffPhaseLimitExceeded,
    /// Latency-corrected device position regressed beyond uncertainty.
    EffectivePositionRegression,
    /// Device consumption advanced faster than elapsed time permits.
    ConsumptionRateExceeded,
    /// Derived media phase regressed beyond adjacent uncertainty.
    PhaseRegression {
        /// Exact detected regression in nanoseconds.
        regression_ns: u128,
        /// Adjacent observation uncertainty allowed by policy.
        allowed_ns: u128,
    },
    /// Preserving monotonic phase would exceed uncertainty policy.
    CorrectedUncertaintyLimitExceeded,
    /// The authoritative physical stream was retired or lost.
    DeviceLost,
}

/// Disposition of the optional frozen callback at a confirmed device loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalAudioObservationStatus {
    /// No sample was submitted.
    Absent,
    /// The device no longer owned the transport clock.
    NoAudioMaster,
    /// The retired stream, sample and current audio anchor did not agree.
    DifferentStream,
    /// The sample predates the latest committed transport timestamp.
    Stale,
    /// The sample is later than the loss notification.
    AfterLoss,
    /// The observation failed validation without changing the active clock.
    Invalid(PlaybackError),
    /// The engine incorporated the observation before handing off.
    Applied,
}

/// Atomic result of retiring one physical audio stream generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioDeviceLossApplication {
    snapshot: PlaybackSnapshot,
    final_observation: FinalAudioObservationStatus,
}

impl AudioDeviceLossApplication {
    /// Authoritative snapshot after the Engine has selected Synthetic Clock
    /// Master (when transport is running) and retired device-clock authority.
    pub const fn snapshot(self) -> PlaybackSnapshot {
        self.snapshot
    }

    /// How the engine handled the final sample before the mandatory handoff.
    pub const fn final_observation(self) -> FinalAudioObservationStatus {
        self.final_observation
    }

    /// Whether a valid final callback observation from the exact authoritative
    /// stream generation contributed to the handoff phase.
    pub const fn final_observation_applied(self) -> bool {
        matches!(self.final_observation, FinalAudioObservationStatus::Applied)
    }
}

/// Read-only authoritative state published to app and UI adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackSnapshot {
    /// Playback Session identity.
    pub epoch: PlaybackEpoch,
    /// Current transport condition.
    pub state: TransportState,
    /// Current exact timeline position.
    pub position: FramePosition,
    /// Exact signed Timeline phase rate retained by this Session.
    pub rate: PlaybackRate,
    /// Current Clock Master, if a clock is running or being primed.
    pub clock_master: Option<ClockMaster>,
    /// Runtime-only Viewer resolution scale.
    pub preview_scale: PreviewResolutionScale,
    /// Revision required on Frame Demands and Deliveries.
    pub quality_revision: u64,
    /// Latest current-epoch audio observation, including quality and underrun evidence.
    pub audio_clock_observation: Option<AudioDeviceClockObservation>,
    /// Latest new-stream phase qualification evidence.
    pub audio_handoff: Option<AudioClockHandoffEvidence>,
    /// Latest fail-closed reason in this contiguous Playback Session.
    pub audio_clock_fallback: Option<AudioClockFallbackReason>,
}

/// Playback state-machine error. Invalid observations never mutate the Engine.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackError {
    /// A native configuration wait did not name current active play intent.
    #[error("native audio configuration hold identity or transport state is invalid")]
    InvalidNativeAudioControlHold,
    /// Runtime timestamp moved backwards.
    #[error("playback timestamp must be monotonic")]
    NonMonotonicTimestamp,
    /// Timeline time base is zero or negative.
    #[error("timeline time base must be positive")]
    InvalidTimeBase,
    /// Realtime transport positions are non-negative within the bound Sequence.
    #[error("playback timeline position must be non-negative")]
    NegativeTimelinePosition,
    /// A Timeline Binding cannot have a negative inclusive content boundary.
    #[error("playback timeline extent must be non-negative")]
    InvalidTimelineExtent,
    /// Exact transport time, clock phase, or identity arithmetic overflowed.
    #[error("playback transport arithmetic overflow")]
    TransportArithmeticOverflow,
    /// An audio observation carried internally inconsistent position evidence.
    #[error("audio clock observation position evidence is invalid")]
    InvalidAudioClockPosition,
    /// A request named a Playback Session other than the current epoch.
    #[error("playback epoch does not match the current session")]
    MismatchedPlaybackEpoch,
    /// Audio sample coordinates from different rates cannot be combined.
    #[error("audio sample rate does not match the active output anchor")]
    MismatchedAudioSampleRate,
    /// The loop or its initial playhead falls outside the playable extent.
    #[error("playback loop exceeds the timeline extent or starts behind the playhead")]
    InvalidPlaybackLoop,
    /// A transport position was expressed on a different grid than its binding.
    #[error("transport position time base does not match its timeline binding")]
    MismatchedTimelineTimeBase,
    /// Revision updates cannot silently switch the bound Sequence.
    #[error("timeline revision update must retain the bound Sequence identity")]
    MismatchedTimelineSequence,
    /// A delivery targeted a different timeline frame than the current demand.
    #[error("frame delivery does not match the active target")]
    MismatchedFrameDelivery,
    /// Recovery policy cannot form a bounded pressure/health window.
    #[error("playback policy is invalid")]
    InvalidPolicy,
    /// Audio observation did not carry a usable sample rate.
    #[error("audio clock observation sample rate must be positive")]
    InvalidAudioSampleRate,
    /// Ordinary realtime audio cannot be Clock Master for reverse or varispeed transport.
    #[error("audio device clock is incompatible with the active playback rate")]
    AudioClockIncompatiblePlaybackRate,
    /// Preview Adapter reported an inconsistent or unbounded lookahead window.
    #[error("video preroll must be a bounded ready prefix of the available media window")]
    InvalidVideoPrerollObservation,
    /// A bounded recovery demand requires the exact current running picture and a future deadline.
    #[error(
        "bounded playback recovery requires the exact current running frame and a future deadline"
    )]
    InvalidRecoveryFrameDemand,
    /// Output retirement could not bind the exact current persistent still picture.
    #[error("output retirement requires the exact current persistent still frame")]
    InvalidStillFrameDemandRenewal,
}

#[derive(Debug, Clone, Copy)]
struct ClockAnchor {
    phase_ns: i128,
    monotonic: MonotonicTimestamp,
}

#[derive(Debug, Clone, Copy)]
struct AudioDeviceClockAnchor {
    stream_generation: u64,
    media_anchor: AudioSamplePosition,
    last_consumed_frames: u64,
    last_effective_consumed_frames: u64,
    last_observed_at: MonotonicTimestamp,
    /// Physical device measurement. Never replace this with a host-clock
    /// extrapolation: even ppm-scale device drift would then accumulate.
    last_media_position_ns: i128,
    /// Holds the previously published phase only until the device catches up.
    phase_floor_ns: Option<i128>,
    last_uncertainty_frames: u32,
    last_clock_offset_ns: Option<i64>,
}

struct AudioClockComparisonBounds {
    advance_ns: u128,
    regression_ns: u128,
}

impl AudioDeviceClockAnchor {
    fn comparison_bounds(
        self,
        next: AudioDeviceClockObservation,
        rate: AudioSampleRate,
        maximum_uncertainty: Duration,
    ) -> Result<Option<AudioClockComparisonBounds>, PlaybackError> {
        // Each observation has its own measurement error. Compare the native
        // correlations from those exact two observations to account for the
        // deviation from nominal motion across their entire interval.
        let endpoint_ns = sample_frames_ns_ceil(
            u64::from(self.last_uncertainty_frames) + u64::from(next.uncertainty_frames),
            rate,
        )?;
        let variation_ns = match (self.last_clock_offset_ns, next.clock_offset_ns) {
            (Some(before), Some(after)) => i128::from(after) - i128::from(before),
            _ => 0,
        };
        if variation_ns.unsigned_abs() > maximum_uncertainty.as_nanos() {
            return Ok(None);
        }
        Ok(Some(AudioClockComparisonBounds {
            advance_ns: endpoint_ns + variation_ns.max(0) as u128,
            regression_ns: endpoint_ns + (-variation_ns).max(0) as u128,
        }))
    }
}

/// Deep, headless Module owning a Playback Session and its realtime invariants.
#[derive(Clone)]
pub struct PlaybackEngine {
    policy: PlaybackPolicy,
    sequence_id: Option<SequenceId>,
    timeline_revision: u64,
    epoch: PlaybackEpoch,
    state: TransportState,
    position: FramePosition,
    rate: PlaybackRate,
    end_frame: i64,
    loop_binding: Option<PlaybackLoop>,
    loop_iteration: i128,
    clock_master: Option<ClockMaster>,
    clock_anchor: ClockAnchor,
    last_timestamp: MonotonicTimestamp,
    preview_scale: PreviewResolutionScale,
    quality_revision: u64,
    quality_change_awaiting_delivery: bool,
    /// Clock-superseded demands observed while waiting for the first terminal
    /// result at a newly selected Preview scale.
    quality_change_missed_demands: usize,
    recent_pressure: Vec<bool>,
    consecutive_healthy: usize,
    next_demand_sequence: u64,
    active_demand: Option<FrameDemand>,
    /// The exact pending demand whose deadline wake a clock tick has handled.
    /// Completion still uses the immutable demand deadline; an unavailable
    /// result must not keep scheduling an already-observed timer at zero delay.
    observed_presentation_deadline: Option<FrameDemandIdentity>,
    terminal_delivery: Option<(PlaybackEpoch, u64, FrameDemandSequence)>,
    priming_current_presentable: bool,
    video_preroll_observation: Option<VideoPrerollObservation>,
    awaiting_audio_source: bool,
    audio_device_anchor: Option<AudioDeviceClockAnchor>,
    last_audio_observation: Option<AudioDeviceClockObservation>,
    last_audio_handoff: Option<AudioClockHandoffEvidence>,
    last_audio_clock_fallback: Option<AudioClockFallbackReason>,
    audio_uncertain_since: Option<MonotonicTimestamp>,
    native_audio_control_hold: Option<NativeAudioControlHold>,
    next_native_audio_control_hold_serial: u64,
}

impl PlaybackEngine {
    /// Create a stopped engine at frame zero with a validated timeline time base.
    pub fn new(time_base: Rational, policy: PlaybackPolicy) -> Result<Self, PlaybackError> {
        validate_time_base(time_base)?;
        if policy.priming_limit.is_zero()
            || policy.minimum_video_preroll_frames > MAX_BOUNDED_VIDEO_PREROLL_FRAMES
            || policy.pressure_window == 0
            || policy.pressure_threshold == 0
            || policy.pressure_threshold > policy.pressure_window
            || policy.healthy_deliveries_to_recover == 0
            || policy.max_audio_clock_uncertainty.is_zero()
            || policy.audio_clock_uncertainty_grace.is_zero()
            || policy.max_audio_handoff_phase_error.is_zero()
            || policy.max_video_presentation_phase_error.is_zero()
        {
            return Err(PlaybackError::InvalidPolicy);
        }
        Ok(Self::from_validated_time_base(time_base, policy))
    }

    fn from_validated_time_base(time_base: Rational, policy: PlaybackPolicy) -> Self {
        let position = FramePosition::new(0, time_base);
        Self {
            policy,
            sequence_id: None,
            timeline_revision: 0,
            epoch: PlaybackEpoch::initial(),
            state: TransportState::Stopped,
            position,
            rate: PlaybackRate::FORWARD_1X,
            end_frame: 0,
            loop_binding: None,
            loop_iteration: 0,
            clock_master: None,
            clock_anchor: ClockAnchor { phase_ns: 0, monotonic: MonotonicTimestamp::ZERO },
            last_timestamp: MonotonicTimestamp::ZERO,
            preview_scale: PreviewResolutionScale::Full,
            quality_revision: 0,
            quality_change_awaiting_delivery: false,
            quality_change_missed_demands: 0,
            recent_pressure: Vec::with_capacity(policy.pressure_window),
            consecutive_healthy: 0,
            next_demand_sequence: 1,
            active_demand: None,
            observed_presentation_deadline: None,
            terminal_delivery: None,
            priming_current_presentable: false,
            video_preroll_observation: None,
            awaiting_audio_source: false,
            audio_device_anchor: None,
            last_audio_observation: None,
            last_audio_handoff: None,
            last_audio_clock_fallback: None,
            audio_uncertain_since: None,
            native_audio_control_hold: None,
            next_native_audio_control_hold_serial: 1,
        }
    }

    /// Atomically bind a Sequence revision and begin bounded playback priming.
    pub fn play_timeline(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.play_timeline_in_place(binding, position, None, now)
        })
    }

    /// Begin playback with the same immutable sample-domain loop as the PCM source.
    /// The output clock stays unwrapped for this Playback Epoch.
    pub fn play_timeline_with_loop(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        sample_loop: AudioSampleLoop,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.play_timeline_in_place(binding, position, Some(sample_loop), now)
        })
    }

    fn play_timeline_in_place(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        sample_loop: Option<AudioSampleLoop>,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        binding.validate_position(position)?;
        let loop_binding = sample_loop
            .map(|samples| PlaybackLoop::bind(samples, position, binding.end_frame))
            .transpose()?;
        self.accept_timestamp(now)?;
        self.apply_timeline_binding(binding);
        self.position = position;
        if self.position.frame > self.end_frame {
            self.position.frame = 0;
        }
        self.bump_epoch()?;
        self.loop_binding = loop_binding;
        self.rate = PlaybackRate::FORWARD_1X;
        self.state = TransportState::Priming;
        self.clock_master = Some(ClockMaster::Synthetic);
        self.reset_runtime_policy()?;
        self.refresh_frame_demand_with_duration(now, self.policy.priming_limit)?;
        self.reanchor(now)?;
        Ok(self.snapshot())
    }

    /// Apply one J/L editorial shuttle transition inside the Playback Session.
    ///
    /// Repeating the active direction doubles the exact rate up to the bounded
    /// editorial maximum. Changing direction, or starting from a non-running
    /// state, begins at 1x. The transition retains exact subframe phase while
    /// running and always primes on Synthetic Clock; only forward 1x may later
    /// qualify an Audio Device Clock handoff.
    pub fn shuttle_timeline(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        direction: PlaybackShuttleDirection,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.shuttle_timeline_in_place(binding, position, direction, now)
        })
    }

    fn shuttle_timeline_in_place(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        direction: PlaybackShuttleDirection,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        binding.validate_position(position)?;
        let was_running = self.transport_intends_playback();
        let phase_ns = if was_running {
            self.project_phase(self.clock_phase_reference_ns(now)?)?.position_ns
        } else {
            timeline_frame_boundary_ns(position)?
        };
        self.accept_timestamp(now)?;
        self.apply_timeline_binding(binding);
        let bounded_phase_ns = phase_ns.clamp(
            0,
            timeline_frame_boundary_ns(FramePosition::new(self.end_frame, position.time_base))?,
        );
        self.position = FramePosition::new(
            timeline_frame_at_ns(bounded_phase_ns, position.time_base)?.min(self.end_frame),
            position.time_base,
        );
        self.rate = if was_running {
            self.rate.next_shuttle_rate(direction)
        } else {
            match direction {
                PlaybackShuttleDirection::Reverse => PlaybackRate::REVERSE_1X,
                PlaybackShuttleDirection::Forward => PlaybackRate::FORWARD_1X,
            }
        };
        self.bump_epoch()?;
        self.state = TransportState::Priming;
        self.clock_master = Some(ClockMaster::Synthetic);
        self.reset_runtime_policy()?;
        self.reanchor_at_phase(now, bounded_phase_ns);
        self.refresh_frame_demand_with_duration(now, self.policy.priming_limit)?;
        Ok(self.snapshot())
    }

    /// Atomically bind a Sequence revision, seek, and preserve play intent.
    ///
    /// Priming, Playing, and Recovering all count as active play intent. An
    /// active seek publishes a bounded current-frame demand in the new epoch;
    /// an inactive seek publishes an untimed demand and remains paused.
    pub fn seek_timeline(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.seek_timeline_in_place(binding, position, now)
        })
    }

    /// Seek while a fresh audio source is being prepared. A running seek's
    /// video demand remains eligible for delivery, but only completion for
    /// the new epoch can release the audio prerequisite.
    pub fn seek_timeline_awaiting_audio_source(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            let snapshot = candidate.seek_timeline_in_place(binding, position, now)?;
            candidate.awaiting_audio_source = snapshot.state == TransportState::Priming
                && snapshot.rate.supports_realtime_audio();
            Ok(snapshot)
        })
    }

    /// Admit an installed source for the exact pending seek epoch. The
    /// synthetic clock cannot start before this observation, including when
    /// the original video deadline expired while audio was being prepared.
    pub fn audio_source_prepared(
        &mut self,
        epoch: PlaybackEpoch,
        now: MonotonicTimestamp,
    ) -> Result<bool, PlaybackError> {
        self.commit_candidate(move |candidate| {
            if candidate.epoch != epoch
                || candidate.state != TransportState::Priming
                || !candidate.awaiting_audio_source
            {
                return Ok(false);
            }
            candidate.accept_timestamp(now)?;
            candidate.awaiting_audio_source = false;
            candidate.reanchor_at_phase(now, candidate.clock_anchor.phase_ns);
            candidate.try_complete_observed_priming(now)?;
            Ok(true)
        })
    }

    /// Bind committed author content without restarting transport.
    ///
    /// The caller supplies the same Sequence and evaluation grid. A new demand
    /// invalidates both pending and consumed pictures, including edits to nested
    /// content whose root revision is unchanged. Timed demands retain their
    /// original deadline; author edits cannot buy another playback budget.
    /// Native audio control holds retain an untimed still demand at the frozen phase.
    /// Sequence/grid changes and positions outside the new extent require an
    /// explicit transport transition instead.
    pub fn revise_timeline(
        &mut self,
        binding: PlaybackTimelineBinding,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            binding.validate_position(candidate.position)?;
            if binding.sequence_id != candidate.sequence_id {
                return Err(PlaybackError::MismatchedTimelineSequence);
            }
            if candidate.position.frame > binding.end_frame {
                return Err(PlaybackError::InvalidTimelineExtent);
            }
            if let Some(loop_binding) = candidate.loop_binding {
                PlaybackLoop::bind(loop_binding.samples, candidate.position, binding.end_frame)?;
            }
            candidate.accept_timestamp(now)?;
            candidate.apply_timeline_binding(binding);
            candidate.priming_current_presentable = false;
            candidate.video_preroll_observation = None;
            if candidate.transport_intends_playback()
                && candidate.state != TransportState::HoldingForNativeAudioControl
            {
                if let Some(deadline) = candidate.active_playback_demand().and_then(|d| d.deadline)
                {
                    candidate.refresh_frame_demand_with_deadline(deadline)?;
                } else {
                    candidate.refresh_frame_demand(now)?;
                }
            } else {
                candidate.refresh_untimed_frame_demand()?;
            }
            Ok(candidate.snapshot())
        })
    }

    fn seek_timeline_in_place(
        &mut self,
        binding: PlaybackTimelineBinding,
        position: FramePosition,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        binding.validate_position(position)?;
        self.accept_timestamp(now)?;
        let was_running = self.transport_intends_playback();
        let loop_binding = self.loop_binding.filter(|_| {
            binding.sequence_id == self.sequence_id && position.time_base == self.position.time_base
        });
        if let Some(loop_binding) = loop_binding {
            PlaybackLoop::bind(loop_binding.samples, position, binding.end_frame)?;
        }
        self.apply_timeline_binding(binding);
        self.seek_after_timestamp(position, loop_binding, was_running, now)
    }

    #[cfg(test)]
    fn play(
        &mut self,
        end_frame: i64,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.accept_timestamp(now)?;
        if end_frame < 0 {
            return Err(PlaybackError::InvalidTimelineExtent);
        }
        self.end_frame = end_frame;
        if self.state == TransportState::Ended || self.position.frame > self.end_frame {
            self.position.frame = 0;
        }
        self.bump_epoch()?;
        self.rate = PlaybackRate::FORWARD_1X;
        self.state = TransportState::Priming;
        self.clock_master = Some(ClockMaster::Synthetic);
        self.reset_runtime_policy()?;
        self.refresh_frame_demand_with_duration(now, self.policy.priming_limit)?;
        self.reanchor(now)?;
        Ok(self.snapshot())
    }

    /// Complete priming without changing the current timeline position.
    pub fn complete_priming(
        &mut self,
        master: ClockMaster,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| candidate.complete_priming_in_place(master, now))
    }

    fn complete_priming_in_place(
        &mut self,
        master: ClockMaster,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.accept_timestamp(now)?;
        if self.state == TransportState::Priming && !self.awaiting_audio_source {
            let priming_phase_ns = self.clock_anchor.phase_ns;
            if master == ClockMaster::AudioDevice {
                if !self.rate.supports_realtime_audio() {
                    return Err(PlaybackError::AudioClockIncompatiblePlaybackRate);
                }
                if self.audio_device_anchor.is_none() {
                    return Err(PlaybackError::InvalidAudioClockPosition);
                }
            }
            self.clock_master = Some(master);
            self.state = TransportState::Playing;
            self.reanchor_at_phase(now, priming_phase_ns);
            self.refresh_frame_demand(now)?;
        }
        Ok(self.snapshot())
    }

    /// Pause at the authoritative position observed at `now`.
    pub fn pause(&mut self, now: MonotonicTimestamp) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| candidate.pause_in_place(now))
    }

    fn pause_in_place(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        if !matches!(
            self.state,
            TransportState::Priming
                | TransportState::Playing
                | TransportState::Recovering
                | TransportState::HoldingForNativeAudioControl
        ) {
            // Pause is an idempotent transport command, not an escape hatch
            // from a correctness blocker or natural end. Still accept the
            // caller's monotonic sample so a later command cannot move time
            // backwards. The command also establishes a fresh stable-output
            // obligation when the previous one already terminated without a
            // presentable frame.
            self.accept_timestamp(now)?;
            self.ensure_pending_untimed_frame_demand()?;
            return Ok(self.snapshot());
        }
        self.advance_position(now)?;
        if self.state != TransportState::Ended {
            let loop_phase =
                self.loop_binding.map(|_| self.clock_phase_reference_ns(now)).transpose()?;
            self.state = TransportState::Paused;
            self.native_audio_control_hold = None;
            self.awaiting_audio_source = false;
            self.clock_master = None;
            if let Some(phase_ns) = loop_phase {
                self.reanchor_at_phase(now, phase_ns);
            } else {
                self.reanchor(now)?;
            }
        }
        self.ensure_pending_untimed_frame_demand()?;
        Ok(self.snapshot())
    }

    /// Stop and return to frame zero.
    pub fn stop(&mut self, now: MonotonicTimestamp) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| candidate.stop_in_place(now))
    }

    fn stop_in_place(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.accept_timestamp(now)?;
        self.bump_epoch()?;
        self.position.frame = 0;
        self.rate = PlaybackRate::FORWARD_1X;
        self.state = TransportState::Stopped;
        self.clock_master = None;
        self.reset_runtime_policy()?;
        self.reanchor(now)?;
        self.refresh_untimed_frame_demand()?;
        Ok(self.snapshot())
    }

    #[cfg(test)]
    fn seek(
        &mut self,
        position: FramePosition,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.accept_timestamp(now)?;
        validate_time_base(position.time_base)?;
        if position.frame < 0 {
            return Err(PlaybackError::NegativeTimelinePosition);
        }
        let was_running = self.transport_intends_playback();
        self.seek_after_timestamp(position, None, was_running, now)
    }

    fn seek_after_timestamp(
        &mut self,
        position: FramePosition,
        loop_binding: Option<PlaybackLoop>,
        was_running: bool,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.bump_epoch()?;
        self.loop_binding = loop_binding;
        self.position = position;
        self.state = if was_running {
            TransportState::Priming
        } else {
            TransportState::Paused
        };
        self.clock_master = was_running.then_some(ClockMaster::Synthetic);
        self.reset_runtime_policy()?;
        self.reanchor(now)?;
        if was_running {
            self.refresh_frame_demand_with_duration(now, self.policy.priming_limit)?;
        } else {
            self.refresh_untimed_frame_demand()?;
        }
        Ok(self.snapshot())
    }

    /// Advance the active Clock Master to `now` and publish the newest frame.
    pub fn tick(&mut self, now: MonotonicTimestamp) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| candidate.tick_in_place(now))
    }

    fn tick_in_place(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.accept_timestamp(now)?;
        if self.state == TransportState::Priming
            && !self.awaiting_audio_source
            && let Some(deadline) = self
                .active_demand
                .and_then(|demand| demand.deadline)
                .filter(|deadline| now >= *deadline)
            && !self.observed_video_preroll_pending()
        {
            self.state = TransportState::Playing;
            self.clock_master = Some(ClockMaster::Synthetic);
            self.reanchor_at_phase(
                deadline.max(self.clock_anchor.monotonic),
                self.clock_anchor.phase_ns,
            );
        }
        self.advance_position(now)?;
        match self.state {
            TransportState::Playing | TransportState::Recovering => {
                self.refresh_frame_demand_if_target_changed(now)?;
                if let Some(demand) = self
                    .pending_frame_demand()
                    .filter(|demand| demand.deadline.is_some_and(|deadline| now >= deadline))
                {
                    self.observed_presentation_deadline = Some(demand.identity());
                }
            }
            TransportState::Ended => {
                self.refresh_untimed_frame_demand_if_target_changed()?;
            }
            _ => {}
        }
        Ok(self.snapshot())
    }

    /// Return the exact remaining duration to the next required Engine wake.
    ///
    /// Priming exposes its bounded fallback deadline even after the current
    /// Frame Demand has received a terminal non-presentable delivery. Running
    /// playback exposes the earlier of the pending presentation phase
    /// deadline until a tick observes it, and its normal Clock wake. An expired
    /// result still waits for its producer's completion notification; observing
    /// its wake does not renew the demand or alter terminal classification.
    /// Audio Device playback retains a
    /// bounded polling fallback because a callback sample may arrive earlier.
    pub fn time_until_next_wake(
        &self,
        now: MonotonicTimestamp,
    ) -> Result<Option<Duration>, PlaybackError> {
        Ok(self.next_wake(now)?.map(PlaybackWake::after))
    }

    /// Return the exact next-wake duration together with its scheduling reason.
    pub fn next_wake(
        &self,
        now: MonotonicTimestamp,
    ) -> Result<Option<PlaybackWake>, PlaybackError> {
        if self.state == TransportState::HoldingForNativeAudioControl {
            return Ok(
                self.native_audio_control_hold.filter(|hold| !hold.finalized).map(|_| {
                    PlaybackWake {
                        after: Duration::from_millis(2),
                        reason: PlaybackWakeReason::NativeAudioOutputQuiescence,
                    }
                }),
            );
        }
        if self.state == TransportState::Priming {
            if self.awaiting_audio_source {
                // Audio preparation completion owns the next clock wake.
                return Ok(None);
            }
            let Some(deadline) = self.active_demand.and_then(|demand| demand.deadline) else {
                return Ok(None);
            };
            if now >= deadline {
                if self.observed_video_preroll_pending() {
                    // Preview result publication owns the next wake. Returning
                    // an already-expired timer here would busy-spin the Window
                    // event loop while the bounded decode prefix is pending.
                    return Ok(None);
                }
                return Ok(Some(PlaybackWake {
                    after: Duration::ZERO,
                    reason: PlaybackWakeReason::PrimingDeadline,
                }));
            }
            return deadline
                .duration_since_origin()
                .checked_sub(now.duration_since_origin())
                .map(|after| {
                    Some(PlaybackWake { after, reason: PlaybackWakeReason::PrimingDeadline })
                })
                .ok_or(PlaybackError::NonMonotonicTimestamp);
        }
        if !matches!(
            self.state,
            TransportState::Playing | TransportState::Recovering
        ) {
            return Ok(None);
        }
        let presentation_wake = self
            .pending_frame_demand()
            .filter(|demand| self.observed_presentation_deadline != Some(demand.identity()))
            .and_then(|demand| demand.deadline)
            .map(|deadline| PlaybackWake {
                after: deadline
                    .duration_since_origin()
                    .checked_sub(now.duration_since_origin())
                    .unwrap_or(Duration::ZERO),
                reason: PlaybackWakeReason::PresentationDeadline,
            });
        let phase_ns = self.clock_phase_reference_ns(now)?;
        let project = self.project_phase(phase_ns)?;
        let remaining_phase_ns = if project.iteration == self.loop_iteration {
            self.phase_ns_until_next_frame_change(project)?
        } else {
            0
        };
        let frame_boundary_wake = runtime_duration_for_phase_delta(remaining_phase_ns, self.rate)?;
        let clock_wake = if self.clock_master == Some(ClockMaster::AudioDevice) {
            // Callback publication can move the physical Audio Device Clock
            // earlier than its extrapolated position, so retain a bounded poll.
            // The projected video boundary is independently authoritative:
            // sleeping the full poll when that boundary is closer would mint
            // the successor Frame Demand late and needlessly spend its phase
            // budget before any Presentation Adapter could act.
            if frame_boundary_wake <= Duration::from_millis(2) {
                PlaybackWake {
                    after: frame_boundary_wake,
                    reason: PlaybackWakeReason::FrameBoundary,
                }
            } else {
                PlaybackWake {
                    after: Duration::from_millis(2),
                    reason: PlaybackWakeReason::AudioDevicePoll,
                }
            }
        } else {
            PlaybackWake {
                after: frame_boundary_wake,
                reason: PlaybackWakeReason::FrameBoundary,
            }
        };
        Ok(Some(presentation_wake.map_or(clock_wake, |wake| {
            if wake.after <= clock_wake.after {
                wake
            } else {
                clock_wake
            }
        })))
    }

    /// Hand off from an unavailable audio device to a continuous synthetic clock.
    pub fn audio_device_lost(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| candidate.audio_device_lost_in_place(now))
    }

    /// Retire one exact physical stream generation and optionally apply its
    /// frozen final callback observation before the continuous handoff.
    ///
    /// The optional observation is advisory continuity evidence: it is applied
    /// only when it belongs to the current epoch and the exact stream that is
    /// presently Audio Device Clock Master. Invalid, stale, or unrelated final
    /// evidence is ignored, but confirmed physical loss still atomically
    /// selects Synthetic Clock Master. The method fails only if the mandatory
    /// loss handoff itself cannot be represented.
    pub fn audio_device_lost_with_final_observation(
        &mut self,
        stream_generation: u64,
        final_observation: Option<AudioDeviceClockObservation>,
        observed_at: MonotonicTimestamp,
    ) -> Result<AudioDeviceLossApplication, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.audio_device_lost_with_final_observation_in_place(
                stream_generation,
                final_observation,
                observed_at,
            )
        })
    }

    fn audio_device_lost_with_final_observation_in_place(
        &mut self,
        stream_generation: u64,
        final_observation: Option<AudioDeviceClockObservation>,
        observed_at: MonotonicTimestamp,
    ) -> Result<AudioDeviceLossApplication, PlaybackError> {
        observed_at.checked_elapsed_since(self.last_timestamp)?;
        let authoritative_generation = self
            .audio_device_anchor
            .filter(|_| self.clock_master == Some(ClockMaster::AudioDevice))
            .map(|anchor| anchor.stream_generation);
        use FinalAudioObservationStatus as Status;
        let final_observation = match (final_observation, authoritative_generation) {
            (None, _) => Status::Absent,
            (Some(_), None) => Status::NoAudioMaster,
            (Some(sample), Some(active))
                if active != stream_generation || sample.stream_generation != active =>
            {
                Status::DifferentStream
            }
            (Some(sample), _) if sample.epoch != self.epoch => {
                Status::Invalid(PlaybackError::MismatchedPlaybackEpoch)
            }
            (Some(sample), _) if sample.observed_at < self.last_timestamp => Status::Stale,
            (Some(sample), _) if sample.observed_at > observed_at => Status::AfterLoss,
            (Some(sample), _) => match self.observe_audio_device_clock(sample) {
                Ok(_) => Status::Applied,
                Err(error) => Status::Invalid(error),
            },
        };
        let snapshot = self.audio_device_lost_in_place(observed_at)?;
        Ok(AudioDeviceLossApplication { snapshot, final_observation })
    }

    fn audio_device_lost_in_place(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.advance_position(now)?;
        self.fallback_audio_clock(AudioClockFallbackReason::DeviceLost, now)?;
        Ok(self.snapshot())
    }

    /// Apply a qualified audio callback-consumption observation.
    ///
    /// Old epochs are ignored. Explicitly unavailable, non-monotonic, or
    /// excessively uncertain observations hand off continuously to Synthetic
    /// Clock Master. A temporarily `Uncertain` active stream retains an existing
    /// Audio Device Master only for the policy's bounded uncertainty grace.
    pub fn observe_audio_device_clock(
        &mut self,
        observation: AudioDeviceClockObservation,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.observe_audio_device_clock_in_place(observation)
        })
    }

    fn observe_audio_device_clock_in_place(
        &mut self,
        observation: AudioDeviceClockObservation,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        if observation.epoch != self.epoch {
            return Ok(self.snapshot());
        }
        if self.state == TransportState::HoldingForNativeAudioControl {
            // Matching quiesced final evidence uses the explicit ticket API.
            return Ok(self.snapshot());
        }
        let observation_rate = AudioSampleRate::new(observation.sample_rate)
            .map_err(|_| PlaybackError::InvalidAudioSampleRate)?;
        if observation.media_anchor.rate() != observation_rate
            || self.sample_loop().is_some_and(|range| range.start().rate() != observation_rate)
        {
            return Err(PlaybackError::MismatchedAudioSampleRate);
        }
        if observation.media_anchor.sample() < 0 {
            return Err(PlaybackError::InvalidAudioClockPosition);
        }
        self.advance_position(observation.observed_at)?;
        self.last_audio_observation = Some(observation);
        if !self.rate.supports_realtime_audio() {
            self.fallback_audio_clock(
                AudioClockFallbackReason::UnsupportedRealtimeRate,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        if self.state == TransportState::Ended {
            self.audio_device_anchor = None;
            self.refresh_untimed_frame_demand_if_target_changed()?;
            return Ok(self.snapshot());
        }
        if observation.state == AudioDeviceClockState::Unavailable {
            self.audio_uncertain_since = None;
            self.fallback_audio_clock(
                AudioClockFallbackReason::DeviceUnavailable,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        // Uncertainty describes the sampled device point, not exact callback
        // identity. Never let its grace period conceal a raw counter rollback,
        // a changed active anchor, or a different unqualified stream.
        if self.audio_device_anchor.is_some_and(|anchor| {
            if anchor.stream_generation == observation.stream_generation {
                observation.consumed_frames < anchor.last_consumed_frames
                    || observation.media_anchor != anchor.media_anchor
            } else {
                observation.state == AudioDeviceClockState::Uncertain
            }
        }) {
            self.audio_uncertain_since = None;
            self.fallback_audio_clock(
                AudioClockFallbackReason::StreamDiscontinuity,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        if observation.state == AudioDeviceClockState::Uncertain {
            let uncertain_since =
                *self.audio_uncertain_since.get_or_insert(observation.observed_at);
            let uncertain_elapsed = observation
                .observed_at
                .duration_since_origin()
                .checked_sub(uncertain_since.duration_since_origin())
                .ok_or(PlaybackError::NonMonotonicTimestamp)?;
            if self.clock_master == Some(ClockMaster::AudioDevice)
                && uncertain_elapsed <= self.policy.audio_clock_uncertainty_grace
            {
                return Ok(self.snapshot());
            }
            self.fallback_audio_clock(
                AudioClockFallbackReason::UncertaintyGraceExpired,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        self.audio_uncertain_since = None;
        let uncertainty_ns =
            sample_frames_ns_ceil(u64::from(observation.uncertainty_frames), observation_rate)?;
        if uncertainty_ns > self.policy.max_audio_clock_uncertainty.as_nanos() {
            self.fallback_audio_clock(
                AudioClockFallbackReason::UncertaintyLimitExceeded,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        if !matches!(
            self.state,
            TransportState::Playing | TransportState::Recovering
        ) {
            return Ok(self.snapshot());
        }

        let measured_effective_consumed = observation
            .consumed_frames
            .checked_sub(observation.estimated_latency_frames as u64)
            .ok_or(PlaybackError::InvalidAudioClockPosition)?;
        let Some(anchor) = self
            .audio_device_anchor
            .filter(|anchor| anchor.stream_generation == observation.stream_generation)
        else {
            let candidate_ns = audio_media_position_ns(observation, measured_effective_consumed)?;
            let reference_ns = self.clock_phase_reference_ns(observation.observed_at)?;
            let phase_error_ns = candidate_ns
                .checked_sub(reference_ns)
                .ok_or(PlaybackError::TransportArithmeticOverflow)?;
            let phase_error_abs = phase_error_ns.unsigned_abs();
            let proven_phase_error_ns = phase_error_abs
                .checked_add(uncertainty_ns)
                .ok_or(PlaybackError::TransportArithmeticOverflow)?;
            let phase_accepted =
                proven_phase_error_ns <= self.policy.max_audio_handoff_phase_error.as_nanos();
            // A qualified device point can still sit slightly behind the
            // continuous Synthetic phase while both positions overlap within
            // the handoff uncertainty. Installing that raw point would make a
            // later tick move a forward Timeline backwards. Preserve the
            // transport-direction high-water phase and carry the displacement
            // into the device clock's uncertainty instead.
            let handoff_phase_ns = if self.rate.is_forward() {
                candidate_ns.max(reference_ns)
            } else {
                candidate_ns.min(reference_ns)
            };
            let handoff_correction_ns = handoff_phase_ns
                .checked_sub(candidate_ns)
                .ok_or(PlaybackError::TransportArithmeticOverflow)?
                .unsigned_abs();
            let handoff_correction_frames = handoff_correction_ns
                .checked_mul(u128::from(observation.sample_rate))
                .and_then(|value| value.checked_add(999_999_999))
                .ok_or(PlaybackError::TransportArithmeticOverflow)?
                / 1_000_000_000;
            let handoff_uncertainty_frames = u128::from(observation.uncertainty_frames)
                .checked_add(handoff_correction_frames)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or(PlaybackError::TransportArithmeticOverflow)?;
            let corrected_uncertainty_accepted =
                sample_frames_ns_ceil(u64::from(handoff_uncertainty_frames), observation_rate)?
                    <= self.policy.max_audio_clock_uncertainty.as_nanos();
            let accepted = phase_accepted && corrected_uncertainty_accepted;
            self.last_audio_handoff = Some(AudioClockHandoffEvidence {
                stream_generation: observation.stream_generation,
                phase_error_ns: i64::try_from(phase_error_ns)
                    .map_err(|_| PlaybackError::TransportArithmeticOverflow)?,
                uncertainty_ns,
                proven_phase_error_ns,
                status: if accepted {
                    AudioClockHandoffStatus::Accepted
                } else {
                    AudioClockHandoffStatus::PhaseRejected
                },
            });
            if !accepted {
                self.fallback_audio_clock(
                    if phase_accepted {
                        AudioClockFallbackReason::CorrectedUncertaintyLimitExceeded
                    } else {
                        AudioClockFallbackReason::HandoffPhaseLimitExceeded
                    },
                    observation.observed_at,
                )?;
                return Ok(self.snapshot());
            }
            self.audio_device_anchor = Some(AudioDeviceClockAnchor {
                stream_generation: observation.stream_generation,
                media_anchor: observation.media_anchor,
                last_consumed_frames: observation.consumed_frames,
                last_effective_consumed_frames: measured_effective_consumed,
                last_observed_at: observation.observed_at,
                last_media_position_ns: candidate_ns,
                phase_floor_ns: (handoff_correction_ns > 0).then_some(handoff_phase_ns),
                last_uncertainty_frames: handoff_uncertainty_frames,
                last_clock_offset_ns: observation.clock_offset_ns,
            });
            self.clock_master = Some(ClockMaster::AudioDevice);
            self.reanchor_at_phase(observation.observed_at, handoff_phase_ns);
            if self.loop_binding.is_some() {
                self.update_loop_position(handoff_phase_ns)?;
            }
            self.refresh_frame_demand_for_clock_handoff(observation.observed_at)?;
            return Ok(self.snapshot());
        };

        // `consumed_frames` is an exact monotonic host callback counter. The
        // effective device position subtracts a sampled playback-delay estimate
        // and is therefore a point inside an uncertainty interval. Across a
        // callback boundary the counter and delay estimate can both advance,
        // making that point move slightly backwards even though the device did
        // not. Preserve the last proven point while the adjacent uncertainty
        // intervals overlap; a larger regression still takes the fail-closed
        // Synthetic handoff above/below.
        let Some(bounds) = anchor.comparison_bounds(
            observation,
            observation_rate,
            self.policy.max_audio_clock_uncertainty,
        )?
        else {
            self.fallback_audio_clock(
                AudioClockFallbackReason::UncertaintyLimitExceeded,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        };
        let effective_consumed = if measured_effective_consumed
            < anchor.last_effective_consumed_frames
        {
            let regression = anchor
                .last_effective_consumed_frames
                .checked_sub(measured_effective_consumed)
                .ok_or(PlaybackError::InvalidAudioClockPosition)?;
            if sample_frames_exceed_duration_ns(regression, observation_rate, bounds.regression_ns)?
            {
                self.fallback_audio_clock(
                    AudioClockFallbackReason::EffectivePositionRegression,
                    observation.observed_at,
                )?;
                return Ok(self.snapshot());
            }
            anchor.last_effective_consumed_frames
        } else {
            measured_effective_consumed
        };

        let observed_elapsed =
            observation.observed_at.checked_elapsed_since(anchor.last_observed_at)?;
        let consumed_delta = effective_consumed
            .checked_sub(anchor.last_effective_consumed_frames)
            .ok_or(PlaybackError::InvalidAudioClockPosition)?;
        let allowed_elapsed_ns = observed_elapsed
            .as_nanos()
            .checked_add(bounds.advance_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        if sample_frames_exceed_duration_ns(consumed_delta, observation_rate, allowed_elapsed_ns)? {
            self.fallback_audio_clock(
                AudioClockFallbackReason::ConsumptionRateExceeded,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }

        let measured_media_position_ns =
            audio_media_position_ns(observation, measured_effective_consumed)?;
        // The previous observation may already have advanced the continuous
        // phase between callbacks. Clamping only its sampled counter would
        // preserve this snapshot but let the next tick rewind the Timeline.
        let prior_phase_ns = self
            .audio_phase_ns_at(observation.observed_at)?
            .ok_or(PlaybackError::InvalidAudioClockPosition)?;
        let phase_regression_ns = prior_phase_ns
            .checked_sub(measured_media_position_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?
            .max(0);
        let phase_regression_ns = u128::try_from(phase_regression_ns)
            .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
        let allowed_phase_regression_ns = bounds.regression_ns;
        if phase_regression_ns > allowed_phase_regression_ns {
            self.fallback_audio_clock(
                AudioClockFallbackReason::PhaseRegression {
                    regression_ns: phase_regression_ns,
                    allowed_ns: allowed_phase_regression_ns,
                },
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        // A temporary published floor must retain its displacement in the
        // error bound. The next anchor still uses the physical device point:
        // feeding the floor back into that measurement would accumulate the
        // host/device ppm difference for the lifetime of the stream.
        let correction_frames = phase_regression_ns
            .checked_mul(u128::from(observation.sample_rate))
            .and_then(|value| value.checked_add(999_999_999))
            .ok_or(PlaybackError::TransportArithmeticOverflow)?
            / 1_000_000_000;
        let corrected_uncertainty_frames = u128::from(observation.uncertainty_frames)
            .checked_add(correction_frames)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        if sample_frames_ns_ceil(u64::from(corrected_uncertainty_frames), observation_rate)?
            > self.policy.max_audio_clock_uncertainty.as_nanos()
        {
            self.fallback_audio_clock(
                AudioClockFallbackReason::CorrectedUncertaintyLimitExceeded,
                observation.observed_at,
            )?;
            return Ok(self.snapshot());
        }
        let media_position_ns = measured_media_position_ns.max(prior_phase_ns);
        if self.loop_binding.is_some() {
            self.update_loop_position(media_position_ns)?;
        } else {
            let target = timeline_frame_at_ns(media_position_ns, self.position.time_base)?;
            self.position.frame = self.position.frame.max(target).min(self.end_frame);
        }
        self.audio_device_anchor = Some(AudioDeviceClockAnchor {
            stream_generation: anchor.stream_generation,
            media_anchor: anchor.media_anchor,
            last_consumed_frames: observation.consumed_frames,
            last_effective_consumed_frames: effective_consumed,
            last_observed_at: observation.observed_at,
            last_media_position_ns: measured_media_position_ns,
            phase_floor_ns: (phase_regression_ns > 0).then_some(media_position_ns),
            last_uncertainty_frames: corrected_uncertainty_frames,
            last_clock_offset_ns: observation.clock_offset_ns,
        });
        self.clock_master = Some(ClockMaster::AudioDevice);
        if self.loop_binding.is_none() && self.position.frame >= self.end_frame {
            self.state = TransportState::Ended;
            self.clock_master = None;
            self.audio_device_anchor = None;
            self.refresh_untimed_frame_demand_if_target_changed()?;
        } else {
            self.refresh_frame_demand_if_target_changed(observation.observed_at)?;
        }
        Ok(self.snapshot())
    }

    /// Classify one current presentation ticket against both its carried
    /// deadline and the live Clock phase at the physical completion instant.
    /// Generic late grace never authorizes output beyond the production A/V
    /// phase budget.
    pub fn frame_presentation_delivery_kind(
        &self,
        ticket: FramePresentationTicket,
        completed_at: MonotonicTimestamp,
    ) -> Result<Option<FrameDeliveryKind>, PlaybackError> {
        let Some(demand) = self.pending_frame_demand() else {
            return Ok(None);
        };
        if demand.identity() != ticket.identity() {
            return Ok(None);
        }
        if demand.kind == FrameDemandKind::TimedPlayback
            && let Some(frames) = self.frame_loop()
        {
            let phase = self.project_phase(self.clock_phase_reference_ns(completed_at)?)?;
            if phase.iteration != self.loop_iteration
                || frames.frame_at_projected_phase(phase, demand.target.time_base)?
                    != demand.target.frame
            {
                return Ok(Some(FrameDeliveryKind::Late));
            }
        }
        let carried_kind = ticket.delivery_kind_at(completed_at);
        if carried_kind == FrameDeliveryKind::Late {
            return Ok(Some(carried_kind));
        }
        let Some(phase) = self.playback_clock_phase_observation_at(completed_at)? else {
            return Ok(Some(carried_kind));
        };
        if phase.master() != ClockMaster::AudioDevice {
            return Ok(Some(carried_kind));
        }
        let target_ns = self.video_presentation_reference_ns(demand.target, demand.kind)?;
        let point_error_ns = phase
            .phase_ns()
            .checked_sub(target_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?
            .unsigned_abs();
        let proven_error_ns = point_error_ns
            .checked_add(phase.uncertainty_ns())
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        Ok(Some(
            if proven_error_ns > self.policy.max_video_presentation_phase_error.as_nanos() {
                FrameDeliveryKind::Late
            } else {
                carried_kind
            },
        ))
    }
    /// Record a timestamp-bound Frame Delivery and apply bounded recovery policy.
    ///
    /// Rejected stale authority is returned as an authenticated application but
    /// cannot mutate the current Playback Session or advance its monotonic
    /// timestamp. Accepted applications bind the exact target and active Clock
    /// phase at the delivery's own completion timestamp.
    pub fn observe_frame_delivery(
        &mut self,
        delivery: FrameDelivery,
    ) -> Result<FrameDeliveryApplication, PlaybackError> {
        self.commit_candidate(move |candidate| candidate.observe_frame_delivery_in_place(delivery))
    }

    fn observe_frame_delivery_in_place(
        &mut self,
        delivery: FrameDelivery,
    ) -> Result<FrameDeliveryApplication, PlaybackError> {
        let transport_state_before = self.state;
        let identity = delivery.identity();
        if identity.epoch != self.epoch || identity.quality_revision != self.quality_revision {
            return Ok(FrameDeliveryApplication {
                delivery,
                accepted: false,
                transport_state_before,
                snapshot: self.snapshot(),
                demand: None,
                clock_phase: None,
                presentation_reference_ns: None,
            });
        }
        let terminal_identity = (identity.epoch, identity.quality_revision, identity.sequence);
        if self.terminal_delivery == Some(terminal_identity) {
            return Ok(FrameDeliveryApplication {
                delivery,
                accepted: false,
                transport_state_before,
                snapshot: self.snapshot(),
                demand: None,
                clock_phase: None,
                presentation_reference_ns: None,
            });
        }
        let Some(active_demand) =
            self.active_demand.filter(|demand| demand.sequence == identity.sequence)
        else {
            return Ok(FrameDeliveryApplication {
                delivery,
                accepted: false,
                transport_state_before,
                snapshot: self.snapshot(),
                demand: None,
                clock_phase: None,
                presentation_reference_ns: None,
            });
        };
        if active_demand.target.frame != identity.target_frame {
            return Err(PlaybackError::MismatchedFrameDelivery);
        }
        let completed_at = delivery.completed_at();
        self.accept_timestamp(completed_at)?;
        if delivery.kind() == FrameDeliveryKind::Blocked {
            self.terminal_delivery = Some(terminal_identity);
            self.state = TransportState::Blocked;
            self.clock_master = None;
            return Ok(FrameDeliveryApplication {
                delivery,
                accepted: true,
                transport_state_before,
                snapshot: self.snapshot(),
                demand: Some(active_demand),
                clock_phase: None,
                presentation_reference_ns: None,
            });
        }

        let pressured = matches!(
            delivery.kind(),
            FrameDeliveryKind::Late | FrameDeliveryKind::Degraded | FrameDeliveryKind::Failed
        );
        self.terminal_delivery = Some(terminal_identity);
        let presentable = matches!(
            delivery.kind(),
            FrameDeliveryKind::Ready | FrameDeliveryKind::Degraded
        );
        let healthy = delivery.kind() == FrameDeliveryKind::Ready;
        let quality_attempt_observed = delivery.kind() != FrameDeliveryKind::Canceled;
        if self.quality_change_awaiting_delivery && quality_attempt_observed {
            self.quality_change_awaiting_delivery = false;
            self.quality_change_missed_demands = 0;
            if healthy {
                // Missed demands accumulated while the new spatial work was
                // still being materialized do not prove that scale is itself
                // insufficient. A timely first result starts a fresh pressure
                // window and prevents Full -> Half -> Quarter thrash.
                self.recent_pressure.clear();
            }
        }
        if self.state == TransportState::Priming && presentable {
            self.priming_current_presentable = true;
            self.try_complete_observed_priming(completed_at)?;
        }
        self.push_pressure(pressured);
        if healthy {
            self.consecutive_healthy = self
                .consecutive_healthy
                .checked_add(1)
                .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        } else if delivery.kind() != FrameDeliveryKind::Canceled {
            self.consecutive_healthy = 0;
        }

        let (pressure_applied, _) = self.apply_pressure_scale_down()?;
        if !pressure_applied
            && self.state == TransportState::Recovering
            && self.consecutive_healthy >= self.policy.healthy_deliveries_to_recover
        {
            let raised = match self.preview_scale {
                PreviewResolutionScale::Quarter => PreviewResolutionScale::Half,
                PreviewResolutionScale::Half | PreviewResolutionScale::Full => {
                    PreviewResolutionScale::Full
                }
            };
            self.begin_quality_revision(raised)?;
            self.quality_change_awaiting_delivery = true;
            if self.preview_scale == PreviewResolutionScale::Full {
                self.state = TransportState::Playing;
            }
        }
        let clock_phase = self.playback_clock_phase_observation_at(completed_at)?;
        let presentation_reference_ns = clock_phase
            .map(|_| self.video_presentation_reference_ns(active_demand.target, active_demand.kind))
            .transpose()?;
        Ok(FrameDeliveryApplication {
            delivery,
            accepted: true,
            transport_state_before,
            snapshot: self.snapshot(),
            demand: Some(active_demand),
            clock_phase,
            presentation_reference_ns,
        })
    }

    /// Record bounded startup media lookahead from the preview Adapter.
    ///
    /// Old Playback Sessions are ignored. A valid observation can release
    /// `Priming` only after the current Frame Demand has also been presented.
    /// `observed_at` is the instant at which the Adapter finished deriving the
    /// readiness fact; when this is the second condition, it becomes the
    /// Synthetic Clock anchor.
    pub fn observe_video_preroll(
        &mut self,
        observation: VideoPrerollObservation,
        observed_at: MonotonicTimestamp,
    ) -> Result<bool, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.observe_video_preroll_in_place(observation, observed_at)
        })
    }

    fn observe_video_preroll_in_place(
        &mut self,
        observation: VideoPrerollObservation,
        observed_at: MonotonicTimestamp,
    ) -> Result<bool, PlaybackError> {
        if self.active_demand.map(FrameDemand::identity) != Some(observation.demand) {
            return Ok(false);
        }
        if observation.ready_media_frames > observation.preservable_media_frames
            || observation.preservable_media_frames > MAX_BOUNDED_VIDEO_PREROLL_FRAMES
        {
            return Err(PlaybackError::InvalidVideoPrerollObservation);
        }
        if self.state != TransportState::Priming {
            return Ok(false);
        }
        let observation = self
            .video_preroll_observation
            .filter(|previous| previous.demand == observation.demand)
            .map_or(observation, |previous| VideoPrerollObservation {
                bounded_cold_activation_ready: previous.bounded_cold_activation_ready
                    || observation.bounded_cold_activation_ready,
                presentation_successor: match (
                    previous.presentation_successor,
                    observation.presentation_successor,
                ) {
                    (VideoPrerollSuccessor::Ready, _) | (_, VideoPrerollSuccessor::Ready) => {
                        VideoPrerollSuccessor::Ready
                    }
                    (VideoPrerollSuccessor::Unavailable, _)
                    | (_, VideoPrerollSuccessor::Unavailable) => VideoPrerollSuccessor::Unavailable,
                    _ => VideoPrerollSuccessor::Pending,
                },
                ..observation
            });
        if self.video_preroll_observation == Some(observation) {
            return Ok(false);
        }
        self.accept_timestamp(observed_at)?;
        self.video_preroll_observation = Some(observation);
        self.try_complete_observed_priming(observed_at)
    }

    /// Return the authoritative read-only snapshot.
    pub const fn snapshot(&self) -> PlaybackSnapshot {
        PlaybackSnapshot {
            epoch: self.epoch,
            state: self.state,
            position: self.position,
            rate: self.rate,
            clock_master: self.clock_master,
            preview_scale: self.preview_scale,
            quality_revision: self.quality_revision,
            audio_clock_observation: self.last_audio_observation,
            audio_handoff: self.last_audio_handoff,
            audio_clock_fallback: self.last_audio_clock_fallback,
        }
    }

    /// Return one frame's runtime period on the bound grid at the active rate.
    ///
    /// The exact rational period is rounded up once to a nanosecond. Adapters
    /// may use it as a diagnostic budget; it neither advances the Clock Master
    /// nor replaces a Frame Demand's timestamp-bound presentation deadline.
    pub fn frame_period(&self) -> Result<Duration, PlaybackError> {
        let numerator = u128::try_from(self.position.time_base.num)
            .map_err(|_| PlaybackError::InvalidTimeBase)?
            .checked_mul(1_000_000_000)
            .and_then(|value| value.checked_mul(u128::from(self.rate.denominator())))
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        let denominator = u128::try_from(self.position.time_base.den)
            .map_err(|_| PlaybackError::InvalidTimeBase)?
            .checked_mul(u128::from(self.rate.magnitude_numerator()))
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        let period_ns = numerator
            .checked_add(denominator.saturating_sub(1))
            .ok_or(PlaybackError::TransportArithmeticOverflow)?
            / denominator;
        nonnegative_ns_duration(
            i128::try_from(period_ns).map_err(|_| PlaybackError::TransportArithmeticOverflow)?,
        )
    }

    /// Latest monotonic timestamp accepted by authoritative Engine state.
    ///
    /// Adapters use this as their sole execution high-water mark. Evidence
    /// collectors observe it but never advance it.
    pub const fn monotonic_high_water(&self) -> MonotonicTimestamp {
        self.last_timestamp
    }

    /// Project the running synthetic clock for speculative work only. An audio
    /// device needs a fresh observation and priming has no moving horizon.
    /// This neither issues a demand nor changes the accepted timestamp.
    pub fn projected_synthetic_frame_at(
        &self,
        now: MonotonicTimestamp,
    ) -> Result<Option<i64>, PlaybackError> {
        if self.clock_master != Some(ClockMaster::Synthetic)
            || !matches!(
                self.state,
                TransportState::Playing | TransportState::Recovering
            )
        {
            return Ok(None);
        }
        now.checked_elapsed_since(self.last_timestamp)?;
        let phase_ns = self.synthetic_phase_ns_at(now)?;
        let frame = if let Some(frames) = self.frame_loop() {
            frames
                .frame_at_projected_phase(self.project_phase(phase_ns)?, self.position.time_base)?
        } else {
            self.non_loop_position(phase_ns)?.0
        };
        Ok(Some(frame))
    }

    /// Return the active frame demand of any lifecycle class.
    ///
    /// Preview adapters must carry the returned demand end-to-end: a timed
    /// playback demand while running, and a persistent still demand while
    /// paused, stopped, or ended.
    pub const fn frame_demand(&self) -> Option<FrameDemand> {
        self.active_demand
    }

    /// Return the active realtime playback demand, if any.
    ///
    /// Ended transport has none: its final-frame obligation is a
    /// [`FrameDemandKind::PersistentStill`] demand instead. Presentation
    /// adapters that need the exact still obligation use
    /// [`Self::frame_demand`].
    pub const fn active_playback_demand(&self) -> Option<FrameDemand> {
        match self.active_demand {
            Some(demand) => match demand.kind {
                FrameDemandKind::TimedPlayback => Some(demand),
                FrameDemandKind::PersistentStill => None,
            },
            None => None,
        }
    }

    /// Return the active demand only while no terminal presentation/decode
    /// observation has consumed it.
    pub const fn pending_frame_demand(&self) -> Option<FrameDemand> {
        if self.terminal_delivery.is_none() {
            self.active_demand
        } else {
            None
        }
    }

    /// Renew a persistent picture after its physical output carrier was retired.
    ///
    /// Both pending and consumed still tickets become stale. Epoch, Timeline
    /// coordinate and quality remain unchanged; timed Playback demands and their
    /// original deadlines are never renewed by this operation. The replacement
    /// owner remains responsible for its bounded construction/shutdown deadline.
    pub fn renew_still_frame_demand_after_output_retirement(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<Option<FrameDemand>, PlaybackError> {
        self.commit_candidate(move |candidate| {
            let Some(demand) = candidate.active_demand else {
                return Ok(None);
            };
            if demand.kind != FrameDemandKind::PersistentStill {
                return Ok(None);
            }
            candidate.accept_timestamp(now)?;
            if !matches!(
                candidate.state,
                TransportState::Stopped
                    | TransportState::Paused
                    | TransportState::Ended
                    | TransportState::HoldingForNativeAudioControl
            ) || demand.epoch != candidate.epoch
                || demand.quality_revision != candidate.quality_revision
                || demand.target != candidate.position
            {
                return Err(PlaybackError::InvalidStillFrameDemandRenewal);
            }
            candidate.refresh_untimed_frame_demand()?;
            Ok(candidate.active_demand)
        })
    }

    /// Reissue the exact current timed picture for one explicitly bounded recovery.
    ///
    /// This seam is reserved for a recovery operation that temporarily made
    /// the current representation unusable while transport retained play
    /// intent. It preserves epoch, target, current quality revision, transport
    /// state, and Clock Master, but publishes a fresh demand sequence whose
    /// deadline is the recovery operation's already-bounded outer deadline. If
    /// the terminal recovery observation itself selected a new quality, this
    /// explicit seam may issue that current quality for the same coordinate;
    /// ordinary quality changes still defer work until a clock boundary.
    pub fn reissue_current_frame_demand_for_recovery(
        &mut self,
        now: MonotonicTimestamp,
        recovery_deadline: MonotonicTimestamp,
    ) -> Result<FrameDemand, PlaybackError> {
        self.commit_candidate(move |candidate| {
            candidate.reissue_current_frame_demand_for_recovery_in_place(now, recovery_deadline)
        })
    }

    fn reissue_current_frame_demand_for_recovery_in_place(
        &mut self,
        now: MonotonicTimestamp,
        recovery_deadline: MonotonicTimestamp,
    ) -> Result<FrameDemand, PlaybackError> {
        self.accept_timestamp(now)?;
        let current_matches = self.active_demand.is_some_and(|demand| {
            demand.kind == FrameDemandKind::TimedPlayback
                && demand.epoch == self.epoch
                && demand.quality_revision == self.quality_revision
                && demand.target == self.position
        });
        let terminal_quality_transition_matches = self.active_demand.is_some_and(|demand| {
            demand.kind == FrameDemandKind::TimedPlayback
                && demand.epoch == self.epoch
                && demand.quality_revision < self.quality_revision
                && demand.target == self.position
                && self.terminal_delivery
                    == Some((demand.epoch, demand.quality_revision, demand.sequence))
        });
        if !matches!(
            self.state,
            TransportState::Playing | TransportState::Recovering
        ) || !(current_matches || terminal_quality_transition_matches)
            || recovery_deadline <= now
        {
            return Err(PlaybackError::InvalidRecoveryFrameDemand);
        }
        self.refresh_frame_demand_with_deadline(recovery_deadline)?;
        self.active_demand.ok_or(PlaybackError::InvalidRecoveryFrameDemand)
    }

    /// Lower the authoritative phase at one exact monotonic instant to an
    /// output-sample coordinate.
    ///
    /// The caller must bind the current Playback Epoch explicitly. While Audio
    /// Device is Clock Master, the requested rate must also match the active
    /// stream anchor. Conversion uses the Engine's checked floor-nanosecond
    /// phase grid followed by nearest-sample rounding; no video-frame
    /// quantization participates in this boundary.
    pub fn authoritative_audio_sample_position_at(
        &self,
        epoch: PlaybackEpoch,
        observed_at: MonotonicTimestamp,
        sample_rate: AudioSampleRate,
    ) -> Result<AudioSamplePosition, PlaybackError> {
        if epoch != self.epoch {
            return Err(PlaybackError::MismatchedPlaybackEpoch);
        }
        observed_at.checked_elapsed_since(self.last_timestamp)?;
        if self.sample_loop().is_some_and(|range| range.start().rate() != sample_rate) {
            return Err(PlaybackError::MismatchedAudioSampleRate);
        }
        if self.clock_master == Some(ClockMaster::AudioDevice) {
            let anchor =
                self.audio_device_anchor.ok_or(PlaybackError::InvalidAudioClockPosition)?;
            if anchor.media_anchor.rate() != sample_rate {
                return Err(PlaybackError::MismatchedAudioSampleRate);
            }
        }
        let phase_ns = self.clock_phase_reference_ns(observed_at)?;
        audio_sample_position_at_phase_ns(phase_ns, sample_rate)
    }

    /// Timeline revision currently associated with the session.
    pub const fn timeline_revision(&self) -> u64 {
        self.timeline_revision
    }

    /// Sample-domain loop bound to the current Playback Epoch.
    pub const fn sample_loop(&self) -> Option<AudioSampleLoop> {
        match self.loop_binding {
            Some(binding) => Some(binding.samples),
            None => None,
        }
    }

    /// Picture traversal derived from the same half-open sample-domain loop.
    pub const fn frame_loop(&self) -> Option<PlaybackFrameLoop> {
        match self.loop_binding {
            Some(binding) => Some(binding.frames),
            None => None,
        }
    }

    /// Sequence currently associated with the session.
    pub const fn sequence_id(&self) -> Option<SequenceId> {
        self.sequence_id
    }

    fn commit_candidate<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, PlaybackError>,
    ) -> Result<T, PlaybackError> {
        let mut candidate = self.clone();
        let result = operation(&mut candidate)?;
        *self = candidate;
        Ok(result)
    }

    fn advance_position(&mut self, now: MonotonicTimestamp) -> Result<(), PlaybackError> {
        self.accept_timestamp(now)?;
        if !matches!(
            self.state,
            TransportState::Playing | TransportState::Recovering
        ) {
            return Ok(());
        }
        let phase_ns = if self.clock_master == Some(ClockMaster::AudioDevice) {
            self.audio_phase_ns_at(now)?.ok_or(PlaybackError::InvalidAudioClockPosition)?
        } else {
            self.synthetic_phase_ns_at(now)?
        };
        if self.loop_binding.is_some() {
            return self.update_loop_position(phase_ns);
        }
        let (frame, reached_boundary) = self.non_loop_position(phase_ns)?;
        self.position.frame = frame;
        if reached_boundary {
            self.state = TransportState::Ended;
            self.clock_master = None;
        }
        Ok(())
    }

    fn non_loop_position(&self, phase_ns: i128) -> Result<(i64, bool), PlaybackError> {
        let terminal_phase_ns = timeline_frame_boundary_ns(FramePosition::new(
            self.end_frame,
            self.position.time_base,
        ))?;
        let bounded_phase_ns = phase_ns.clamp(0, terminal_phase_ns);
        let target = timeline_frame_at_ns(bounded_phase_ns, self.position.time_base)?;
        let reached_boundary = if self.rate.is_forward() {
            phase_ns >= terminal_phase_ns
        } else {
            phase_ns <= 0
        };
        Ok((target.min(self.end_frame), reached_boundary))
    }

    fn clock_phase_reference_ns(&self, now: MonotonicTimestamp) -> Result<i128, PlaybackError> {
        if self.state == TransportState::HoldingForNativeAudioControl {
            return self
                .native_audio_control_hold
                .map(|hold| hold.phase_ns)
                .ok_or(PlaybackError::InvalidNativeAudioControlHold);
        }
        // Paused has no running clock. Its accepted anchor can still carry an
        // exact subframe phase that the published video coordinate cannot.
        if self.state == TransportState::Paused {
            return Ok(self.clock_anchor.phase_ns);
        }
        if self.clock_master == Some(ClockMaster::AudioDevice) {
            return self.audio_phase_ns_at(now)?.ok_or(PlaybackError::InvalidAudioClockPosition);
        }
        if self.clock_master == Some(ClockMaster::Synthetic)
            && matches!(
                self.state,
                TransportState::Priming | TransportState::Playing | TransportState::Recovering
            )
        {
            if self.state == TransportState::Priming {
                return Ok(self.clock_anchor.phase_ns);
            }
            return self.synthetic_phase_ns_at(now);
        }
        timeline_frame_boundary_ns(self.position)
    }

    fn project_phase(&self, phase_ns: i128) -> Result<ProjectedPhase, PlaybackError> {
        if let Some(binding) = self.loop_binding {
            return project_loop_phase(binding.samples, phase_ns);
        }
        Ok(ProjectedPhase {
            position_ns: phase_ns,
            iteration: 0,
            until_wrap_ns: i128::MAX,
        })
    }

    fn update_loop_position(&mut self, phase_ns: i128) -> Result<(), PlaybackError> {
        let phase = self.project_phase(phase_ns)?;
        let frames = self.frame_loop().ok_or(PlaybackError::InvalidPlaybackLoop)?;
        self.position.frame = frames.frame_at_projected_phase(phase, self.position.time_base)?;
        if phase.iteration != self.loop_iteration {
            self.loop_iteration = phase.iteration;
            // Even if an entire cycle elapsed between observations and the
            // requested frame is the same, the previous delivery window is over.
            self.active_demand = None;
            self.terminal_delivery = None;
        }
        Ok(())
    }

    fn playback_clock_phase_observation_at(
        &self,
        observed_at: MonotonicTimestamp,
    ) -> Result<Option<PlaybackClockPhaseObservation>, PlaybackError> {
        let Some(master) = self.clock_master else {
            return Ok(None);
        };
        let phase_ns = self.project_phase(self.clock_phase_reference_ns(observed_at)?)?.position_ns;
        let uncertainty_ns = match master {
            ClockMaster::Synthetic => 0,
            ClockMaster::AudioDevice => self.audio_clock_uncertainty_ns_at(observed_at)?,
        };
        Ok(Some(PlaybackClockPhaseObservation {
            epoch: self.epoch,
            master,
            observed_at,
            phase_ns,
            uncertainty_ns,
        }))
    }

    fn audio_phase_ns_at(&self, now: MonotonicTimestamp) -> Result<Option<i128>, PlaybackError> {
        let Some(anchor) = self.audio_device_anchor else {
            return Ok(None);
        };
        let elapsed = now.checked_elapsed_since(anchor.last_observed_at)?;
        let elapsed_ns = i128::try_from(elapsed.as_nanos())
            .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
        let measured_phase = anchor
            .last_media_position_ns
            .checked_add(elapsed_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        Ok(Some(
            anchor.phase_floor_ns.map_or(measured_phase, |floor| measured_phase.max(floor)),
        ))
    }

    fn audio_clock_uncertainty_ns_at(
        &self,
        now: MonotonicTimestamp,
    ) -> Result<u128, PlaybackError> {
        let anchor = self.audio_device_anchor.ok_or(PlaybackError::InvalidAudioClockPosition)?;
        let callback_age_ns = now.checked_elapsed_since(anchor.last_observed_at)?.as_nanos();
        sample_frames_ns_ceil(
            u64::from(anchor.last_uncertainty_frames),
            anchor.media_anchor.rate(),
        )?
        .checked_add(callback_age_ns)
        .ok_or(PlaybackError::TransportArithmeticOverflow)
    }

    fn synthetic_phase_ns_at(&self, now: MonotonicTimestamp) -> Result<i128, PlaybackError> {
        let elapsed = now.checked_elapsed_since(self.clock_anchor.monotonic)?;
        let elapsed_ns = i128::try_from(elapsed.as_nanos())
            .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
        // Round elapsed phase magnitude toward zero for both directions, then
        // apply direction. Using signed Euclidean division here would round a
        // fractional reverse phase toward negative infinity and cross every
        // reverse boundary up to one nanosecond earlier than its forward twin.
        let phase_delta_magnitude_ns = elapsed_ns
            .checked_mul(i128::from(self.rate.magnitude_numerator()))
            .ok_or(PlaybackError::TransportArithmeticOverflow)?
            / i128::from(self.rate.denominator());
        let phase_delta_ns = if self.rate.is_forward() {
            phase_delta_magnitude_ns
        } else {
            -phase_delta_magnitude_ns
        };
        self.clock_anchor
            .phase_ns
            .checked_add(phase_delta_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)
    }

    fn phase_ns_until_next_frame_change(
        &self,
        phase: ProjectedPhase,
    ) -> Result<i128, PlaybackError> {
        let phase_ns = phase.position_ns;
        if self.rate.is_forward() {
            let successor = self
                .position
                .frame
                .checked_add(1)
                .ok_or(PlaybackError::TransportArithmeticOverflow)?;
            if self.frame_loop().is_some_and(|range| self.position.frame == range.last) {
                return Ok(phase.until_wrap_ns);
            }
            let boundary_ns =
                timeline_frame_boundary_ns(FramePosition::new(successor, self.position.time_base))?;
            boundary_ns
                .checked_sub(phase_ns)
                .map(|remaining| remaining.max(0).min(phase.until_wrap_ns))
                .ok_or(PlaybackError::TransportArithmeticOverflow)
        } else {
            let boundary_ns = timeline_position_ns_floor(FramePosition::new(
                self.position.frame,
                self.position.time_base,
            ))?;
            phase_ns
                .checked_sub(boundary_ns)
                .map(|remaining| remaining.max(0))
                .ok_or(PlaybackError::TransportArithmeticOverflow)
        }
    }

    fn accept_timestamp(&mut self, now: MonotonicTimestamp) -> Result<(), PlaybackError> {
        now.checked_elapsed_since(self.last_timestamp)?;
        self.last_timestamp = now;
        Ok(())
    }

    fn apply_timeline_binding(&mut self, binding: PlaybackTimelineBinding) {
        self.sequence_id = binding.sequence_id;
        self.timeline_revision = binding.timeline_revision;
        self.end_frame = binding.end_frame;
    }

    fn transport_intends_playback(&self) -> bool {
        matches!(
            self.state,
            TransportState::Priming
                | TransportState::Playing
                | TransportState::Recovering
                | TransportState::HoldingForNativeAudioControl
        )
    }

    fn bump_epoch(&mut self) -> Result<(), PlaybackError> {
        self.native_audio_control_hold = None;
        self.awaiting_audio_source = false;
        self.loop_binding = None;
        self.loop_iteration = 0;
        self.epoch.revision = self
            .epoch
            .revision
            .checked_add(1)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        Ok(())
    }

    fn reanchor(&mut self, now: MonotonicTimestamp) -> Result<(), PlaybackError> {
        let phase_ns = timeline_frame_boundary_ns(self.position)?;
        self.reanchor_at_phase(now, phase_ns);
        Ok(())
    }

    fn reanchor_at_phase(&mut self, now: MonotonicTimestamp, phase_ns: i128) {
        self.clock_anchor = ClockAnchor { phase_ns, monotonic: now };
    }

    fn fallback_audio_clock(
        &mut self,
        reason: AudioClockFallbackReason,
        now: MonotonicTimestamp,
    ) -> Result<(), PlaybackError> {
        self.last_audio_clock_fallback = Some(reason);
        self.handoff_to_synthetic(now)
    }

    fn handoff_to_synthetic(&mut self, now: MonotonicTimestamp) -> Result<(), PlaybackError> {
        let handed_off = matches!(
            self.state,
            TransportState::Playing | TransportState::Recovering
        ) && self.clock_master != Some(ClockMaster::Synthetic);
        if handed_off {
            let phase_ns = if self.clock_master == Some(ClockMaster::AudioDevice) {
                self.audio_phase_ns_at(now)?.ok_or(PlaybackError::InvalidAudioClockPosition)?
            } else {
                timeline_frame_boundary_ns(self.position)?
            };
            if self.loop_binding.is_some() {
                self.update_loop_position(phase_ns)?;
            } else {
                self.position.frame =
                    timeline_frame_at_ns(phase_ns, self.position.time_base)?.min(self.end_frame);
            }
            self.clock_master = Some(ClockMaster::Synthetic);
            self.reanchor_at_phase(now, phase_ns);
        }
        self.audio_device_anchor = None;
        if matches!(
            self.state,
            TransportState::Playing | TransportState::Recovering
        ) {
            if handed_off {
                self.refresh_frame_demand_for_clock_handoff(now)?;
            } else {
                self.refresh_frame_demand_if_target_changed(now)?;
            }
        }
        Ok(())
    }

    // The delivery closing a pressure window still belongs to the old scale.
    // Neither its healthy streak nor its window can qualify the next revision.
    fn begin_quality_revision(
        &mut self,
        scale: PreviewResolutionScale,
    ) -> Result<(), PlaybackError> {
        self.quality_revision = self
            .quality_revision
            .checked_add(1)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        self.preview_scale = scale;
        self.recent_pressure.clear();
        self.consecutive_healthy = 0;
        self.quality_change_missed_demands = 0;
        Ok(())
    }

    fn reset_runtime_policy(&mut self) -> Result<(), PlaybackError> {
        self.begin_quality_revision(PreviewResolutionScale::Full)?;
        self.quality_change_awaiting_delivery = false;
        self.active_demand = None;
        self.terminal_delivery = None;
        self.priming_current_presentable = false;
        self.video_preroll_observation = None;
        self.audio_device_anchor = None;
        self.last_audio_observation = None;
        self.last_audio_handoff = None;
        self.last_audio_clock_fallback = None;
        self.audio_uncertain_since = None;
        Ok(())
    }

    fn try_complete_observed_priming(
        &mut self,
        observed_at: MonotonicTimestamp,
    ) -> Result<bool, PlaybackError> {
        if self.state != TransportState::Priming
            || self.awaiting_audio_source
            || !self.priming_current_presentable
        {
            return Ok(false);
        }
        let preroll_satisfied = if self.policy.minimum_video_preroll_frames == 0 {
            true
        } else {
            self.video_preroll_observation.is_some_and(|observation| {
                let required = self
                    .policy
                    .minimum_video_preroll_frames
                    .min(observation.preservable_media_frames);
                observation.ready_media_frames >= required
                    && observation.bounded_cold_activation_ready
            })
        };
        let presentation_preroll_satisfied = self.policy.minimum_video_preroll_frames == 0
            || self.video_preroll_observation.is_some_and(|observation| {
                match observation.presentation_successor {
                    VideoPrerollSuccessor::Pending => false,
                    VideoPrerollSuccessor::Ready => true,
                    VideoPrerollSuccessor::Unavailable => self
                        .active_demand
                        .and_then(|demand| demand.deadline)
                        .is_some_and(|deadline| observed_at >= deadline),
                }
            });
        if !preroll_satisfied || !presentation_preroll_satisfied {
            return Ok(false);
        }
        self.state = TransportState::Playing;
        self.clock_master = Some(ClockMaster::Synthetic);
        self.reanchor_at_phase(observed_at, self.clock_anchor.phase_ns);
        Ok(true)
    }

    fn observed_video_preroll_pending(&self) -> bool {
        self.priming_current_presentable
            && self.policy.minimum_video_preroll_frames > 0
            && self.video_preroll_observation.is_some_and(|observation| {
                let required = self
                    .policy
                    .minimum_video_preroll_frames
                    .min(observation.preservable_media_frames);
                observation.ready_media_frames < required
                    || !observation.bounded_cold_activation_ready
                    || observation.presentation_successor == VideoPrerollSuccessor::Pending
            })
    }

    fn refresh_frame_demand_if_target_changed(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<(), PlaybackError> {
        let completed_current_coordinate = self.active_demand.is_some_and(|demand| {
            demand.epoch == self.epoch
                && demand.target == self.position
                && self.terminal_delivery
                    == Some((demand.epoch, demand.quality_revision, demand.sequence))
        });
        if completed_current_coordinate {
            // A terminal delivery can atomically select the next Preview scale.
            // The already-presented coordinate has spent its presentation
            // opportunity; subframe clock observations must not turn that
            // policy revision into replacement current-frame authority. The
            // next real clock boundary publishes the new scale for its newly
            // current coordinate through the ordinary path below.
            return Ok(());
        }
        let current_matches = self.active_demand.is_some_and(|demand| {
            demand.epoch == self.epoch
                && demand.quality_revision == self.quality_revision
                && demand.target == self.position
        });
        if !current_matches {
            let missed_presentation = self.active_demand.is_some_and(|demand| {
                demand.kind == FrameDemandKind::TimedPlayback
                    && demand.epoch == self.epoch
                    && demand.quality_revision == self.quality_revision
                    && demand.target != self.position
                    && self.terminal_delivery
                        != Some((demand.epoch, demand.quality_revision, demand.sequence))
                    && matches!(
                        self.state,
                        TransportState::Playing | TransportState::Recovering
                    )
            });
            if missed_presentation {
                if self.quality_change_awaiting_delivery {
                    self.quality_change_missed_demands = self
                        .quality_change_missed_demands
                        .checked_add(1)
                        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
                    if self.quality_change_missed_demands >= self.policy.pressure_window {
                        // A complete pressure window of clock-superseded
                        // demands is itself a bounded terminal observation:
                        // the new representation has not produced one current
                        // frame within its useful presentation interval. Do
                        // not wait forever for a stale execution result before
                        // trying the next bounded recovery scale.
                        self.quality_change_awaiting_delivery = false;
                        self.quality_change_missed_demands = 0;
                    }
                }
                self.push_pressure(true);
                self.consecutive_healthy = 0;
                self.apply_pressure_scale_down()?;
            }
            // A clock boundary always needs one demand for the newly current
            // coordinate. Quality transitions caused by the old coordinate's
            // terminal result deliberately defer here instead of reissuing
            // that already completed coordinate against its spent deadline.
            self.refresh_frame_demand(now)?;
        }
        Ok(())
    }

    fn apply_pressure_scale_down(&mut self) -> Result<(bool, bool), PlaybackError> {
        if self.quality_change_awaiting_delivery
            || self.pressure_count() < self.policy.pressure_threshold
            || self.recent_pressure.len() != self.policy.pressure_window
            || !matches!(
                self.state,
                TransportState::Playing | TransportState::Recovering
            )
        {
            return Ok((false, false));
        }

        self.state = TransportState::Recovering;
        let lowered = self.preview_scale.lower();
        let quality_changed = lowered != self.preview_scale;
        if quality_changed {
            self.begin_quality_revision(lowered)?;
            self.quality_change_awaiting_delivery = true;
        } else {
            self.recent_pressure.clear();
        }
        Ok((true, quality_changed))
    }

    fn refresh_frame_demand_for_clock_handoff(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<(), PlaybackError> {
        if self.pending_frame_demand().is_some() {
            self.refresh_frame_demand(now)
        } else {
            self.refresh_frame_demand_if_target_changed(now)
        }
    }

    fn refresh_untimed_frame_demand_if_target_changed(&mut self) -> Result<(), PlaybackError> {
        let current_matches = self.active_demand.is_some_and(|demand| {
            demand.epoch == self.epoch
                && demand.quality_revision == self.quality_revision
                && demand.target == self.position
                && demand.kind == FrameDemandKind::PersistentStill
        });
        if !current_matches {
            self.refresh_untimed_frame_demand()?;
        }
        Ok(())
    }

    fn ensure_pending_untimed_frame_demand(&mut self) -> Result<(), PlaybackError> {
        let pending_matches = self.pending_frame_demand().is_some_and(|demand| {
            demand.epoch == self.epoch
                && demand.quality_revision == self.quality_revision
                && demand.target == self.position
                && demand.kind == FrameDemandKind::PersistentStill
        });
        if !pending_matches {
            self.refresh_untimed_frame_demand()?;
        }
        Ok(())
    }

    fn refresh_frame_demand(&mut self, now: MonotonicTimestamp) -> Result<(), PlaybackError> {
        let computed_deadline = self.computed_frame_demand_deadline(now)?;
        let deadline = self
            .active_demand
            .filter(|demand| {
                demand.epoch == self.epoch
                    && demand.target == self.position
                    && demand.kind == FrameDemandKind::TimedPlayback
            })
            .and_then(|demand| demand.deadline)
            .map_or(computed_deadline, |existing| {
                existing.min(computed_deadline)
            });
        self.refresh_frame_demand_with_deadline(deadline)
    }

    fn computed_frame_demand_deadline(
        &self,
        now: MonotonicTimestamp,
    ) -> Result<MonotonicTimestamp, PlaybackError> {
        let phase_ns = self.clock_phase_reference_ns(now)?;
        let project = self.project_phase(phase_ns)?;
        let remaining_phase_ns = self.phase_ns_until_next_frame_change(project)?;
        let frame_boundary_deadline = checked_timestamp_add(
            now,
            runtime_duration_for_phase_delta(remaining_phase_ns, self.rate)?,
        )?;
        let phase_deadline = self.video_presentation_phase_deadline(now, project.position_ns)?;
        Ok(frame_boundary_deadline.min(phase_deadline))
    }

    fn video_presentation_reference_ns(
        &self,
        target: FramePosition,
        kind: FrameDemandKind,
    ) -> Result<i128, PlaybackError> {
        let nominal = timeline_position_ns_floor(target)?;
        if kind == FrameDemandKind::TimedPlayback
            && self.loop_iteration > 0
            && let Some(binding) = self.loop_binding
            && target.frame == binding.frames.first
        {
            // The opening picture begins at the loop's first owned sample
            // after a wrap. The initial traversal can still use its full span.
            return Ok(nominal.max(audio_sample_position_ns_ceil(binding.samples.start())?));
        }
        Ok(nominal)
    }

    fn video_presentation_phase_deadline(
        &self,
        now: MonotonicTimestamp,
        phase_ns: i128,
    ) -> Result<MonotonicTimestamp, PlaybackError> {
        let target_ns =
            self.video_presentation_reference_ns(self.position, FrameDemandKind::TimedPlayback)?;
        let point_error_ns = phase_ns
            .checked_sub(target_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?
            .unsigned_abs();
        let uncertainty_ns = match self.clock_master {
            Some(ClockMaster::AudioDevice) => self.audio_clock_uncertainty_ns_at(now)?,
            _ => 0,
        };
        let proven_error_ns = point_error_ns
            .checked_add(uncertainty_ns)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        let remaining_budget_ns = self
            .policy
            .max_video_presentation_phase_error
            .as_nanos()
            .saturating_sub(proven_error_ns);

        // Between callback observations, the extrapolated audio point phase
        // advances once while callback-age uncertainty advances once more.
        // Synthetic Clock has no such uncertainty growth. An earlier retained
        // deadline is intentionally never extended by a later observation.
        let allowable_delay_ns = if self.clock_master == Some(ClockMaster::AudioDevice) {
            remaining_budget_ns / 2
        } else {
            remaining_budget_ns
        };
        let allowable_phase_ns = i128::try_from(allowable_delay_ns)
            .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
        checked_timestamp_add(
            now,
            runtime_duration_for_phase_delta(allowable_phase_ns, self.rate)?,
        )
    }

    fn refresh_frame_demand_with_duration(
        &mut self,
        now: MonotonicTimestamp,
        useful_duration: Duration,
    ) -> Result<(), PlaybackError> {
        self.refresh_frame_demand_with_deadline(checked_timestamp_add(now, useful_duration)?)
    }

    fn refresh_frame_demand_with_deadline(
        &mut self,
        deadline: MonotonicTimestamp,
    ) -> Result<(), PlaybackError> {
        validate_time_base(self.position.time_base)?;
        let sequence = FrameDemandSequence(self.next_demand_sequence);
        self.next_demand_sequence = self
            .next_demand_sequence
            .checked_add(1)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        self.active_demand = Some(FrameDemand {
            kind: FrameDemandKind::TimedPlayback,
            epoch: self.epoch,
            quality_revision: self.quality_revision,
            sequence,
            sequence_id: self.sequence_id,
            timeline_revision: self.timeline_revision,
            target: self.position,
            deadline: Some(deadline),
            late_presentation_grace_ns: self.late_presentation_grace_ns()?,
            preview_scale: self.preview_scale,
        });
        self.terminal_delivery = None;
        Ok(())
    }

    fn refresh_untimed_frame_demand(&mut self) -> Result<(), PlaybackError> {
        validate_time_base(self.position.time_base)?;
        let sequence = FrameDemandSequence(self.next_demand_sequence);
        self.next_demand_sequence = self
            .next_demand_sequence
            .checked_add(1)
            .ok_or(PlaybackError::TransportArithmeticOverflow)?;
        self.active_demand = Some(FrameDemand {
            kind: FrameDemandKind::PersistentStill,
            epoch: self.epoch,
            quality_revision: self.quality_revision,
            sequence,
            sequence_id: self.sequence_id,
            timeline_revision: self.timeline_revision,
            target: self.position,
            deadline: None,
            late_presentation_grace_ns: 0,
            preview_scale: self.preview_scale,
        });
        self.terminal_delivery = None;
        Ok(())
    }

    /// Bound the late-presentation grace so a degraded delivery is never
    /// published more than one half frame interval after the last useful
    /// presentation time. The phase budget already constrains the deadline;
    /// this clamps only the jitter absorption window.
    fn late_presentation_grace_ns(&self) -> Result<u64, PlaybackError> {
        let policy_grace_ns =
            u64::try_from(self.policy.late_presentation_grace.as_nanos()).unwrap_or(u64::MAX);
        if policy_grace_ns == 0 {
            return Ok(0);
        }
        let frame_boundary_ns =
            timeline_frame_boundary_ns(FramePosition::new(1, self.position.time_base))?;
        let half_frame_phase_ns = frame_boundary_ns.checked_div(2).unwrap_or(i128::MAX);
        let half_frame_runtime = runtime_duration_for_phase_delta(half_frame_phase_ns, self.rate)?;
        let half_frame_ns = u64::try_from(half_frame_runtime.as_nanos()).unwrap_or(u64::MAX);
        Ok(policy_grace_ns.min(half_frame_ns))
    }

    fn push_pressure(&mut self, pressured: bool) {
        if self.policy.pressure_window == 0 {
            return;
        }
        if self.recent_pressure.len() == self.policy.pressure_window {
            self.recent_pressure.remove(0);
        }
        self.recent_pressure.push(pressured);
    }

    fn pressure_count(&self) -> usize {
        self.recent_pressure.iter().filter(|value| **value).count()
    }
}

impl Default for PlaybackEngine {
    fn default() -> Self {
        Self::from_validated_time_base(Rational::new(1, 25), PlaybackPolicy::default())
    }
}

fn validate_time_base(value: Rational) -> Result<(), PlaybackError> {
    if value.num <= 0 || value.den <= 0 {
        Err(PlaybackError::InvalidTimeBase)
    } else {
        Ok(())
    }
}

fn checked_timestamp_add(
    timestamp: MonotonicTimestamp,
    duration: Duration,
) -> Result<MonotonicTimestamp, PlaybackError> {
    timestamp
        .duration_since_origin()
        .checked_add(duration)
        .map(MonotonicTimestamp::from_duration)
        .ok_or(PlaybackError::TransportArithmeticOverflow)
}

fn nonnegative_ns_duration(nanos: i128) -> Result<Duration, PlaybackError> {
    let nanos = u128::try_from(nanos).map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
    let seconds = nanos / 1_000_000_000;
    let subsecond_nanos = nanos % 1_000_000_000;
    Ok(Duration::new(
        u64::try_from(seconds).map_err(|_| PlaybackError::TransportArithmeticOverflow)?,
        u32::try_from(subsecond_nanos).map_err(|_| PlaybackError::TransportArithmeticOverflow)?,
    ))
}

fn runtime_duration_for_phase_delta(
    phase_delta_ns: i128,
    rate: PlaybackRate,
) -> Result<Duration, PlaybackError> {
    let phase_delta_ns =
        u128::try_from(phase_delta_ns).map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
    let numerator = phase_delta_ns
        .checked_mul(u128::from(rate.denominator()))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let denominator = u128::from(rate.magnitude_numerator());
    let runtime_ns = numerator
        .checked_add(denominator.saturating_sub(1))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?
        / denominator;
    let runtime_ns =
        i128::try_from(runtime_ns).map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
    nonnegative_ns_duration(runtime_ns)
}

fn sample_frames_ns_ceil(frames: u64, sample_rate: AudioSampleRate) -> Result<u128, PlaybackError> {
    let numerator = u128::from(frames)
        .checked_mul(1_000_000_000)
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let denominator = u128::from(sample_rate.hz());
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    quotient
        .checked_add(u128::from(remainder != 0))
        .ok_or(PlaybackError::TransportArithmeticOverflow)
}

fn sample_frames_exceed_duration_ns(
    frames: u64,
    sample_rate: AudioSampleRate,
    duration_ns: u128,
) -> Result<bool, PlaybackError> {
    let frame_time_numerator = u128::from(frames)
        .checked_mul(1_000_000_000)
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let duration_at_rate = duration_ns
        .checked_mul(u128::from(sample_rate.hz()))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    Ok(frame_time_numerator > duration_at_rate)
}

fn audio_media_position_ns(
    observation: AudioDeviceClockObservation,
    effective_consumed_frames: u64,
) -> Result<i128, PlaybackError> {
    let rate = AudioSampleRate::new(observation.sample_rate)
        .map_err(|_| PlaybackError::InvalidAudioSampleRate)?;
    if observation.media_anchor.rate() != rate {
        return Err(PlaybackError::MismatchedAudioSampleRate);
    }
    let consumed = i64::try_from(effective_consumed_frames)
        .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
    let sample = observation
        .media_anchor
        .sample()
        .checked_add(consumed)
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    if sample < 0 {
        return Err(PlaybackError::InvalidAudioClockPosition);
    }
    audio_sample_position_ns_floor(AudioSamplePosition::new(sample, rate))
}

fn audio_sample_position_ns_floor(position: AudioSamplePosition) -> Result<i128, PlaybackError> {
    if position.sample() < 0 {
        return Err(PlaybackError::InvalidAudioClockPosition);
    }
    i128::from(position.sample())
        .checked_mul(1_000_000_000)
        .ok_or(PlaybackError::TransportArithmeticOverflow)
        .map(|numerator| numerator.div_euclid(i128::from(position.rate().hz())))
}

fn audio_sample_position_ns_ceil(position: AudioSamplePosition) -> Result<i128, PlaybackError> {
    let sample =
        u64::try_from(position.sample()).map_err(|_| PlaybackError::InvalidAudioClockPosition)?;
    i128::try_from(sample_frames_ns_ceil(sample, position.rate())?)
        .map_err(|_| PlaybackError::TransportArithmeticOverflow)
}

#[derive(Clone, Copy)]
struct ProjectedPhase {
    position_ns: i128,
    iteration: i128,
    until_wrap_ns: i128,
}

/// The inclusive picture range owned by the samples inside a playback loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackFrameLoop {
    first: i64,
    last: i64,
}

impl PlaybackFrameLoop {
    fn frame_at_projected_phase(
        self,
        phase: ProjectedPhase,
        time_base: Rational,
    ) -> Result<i64, PlaybackError> {
        Ok(timeline_frame_at_ns(phase.position_ns, time_base)?.min(self.last))
    }

    /// Traverse in forward playback order, including an initial prefix before
    /// the first wrap. The caller supplies a bounded lookahead offset.
    pub fn frame_at_offset(self, current_frame: i64, offset: usize) -> Option<i64> {
        let frame = i128::from(current_frame) + i128::try_from(offset).ok()?;
        let last = i128::from(self.last);
        let first = i128::from(self.first);
        if frame <= last {
            i64::try_from(frame).ok()
        } else {
            i64::try_from(first + (frame - last - 1) % (last - first + 1)).ok()
        }
    }

    /// Distance to the next visit to a distinct picture in traversal order.
    pub fn offset_to_frame(self, current: i64, target: i64) -> Option<usize> {
        if target > self.last || current > self.last || target == current {
            return None;
        }
        let direct = i128::from(target) - i128::from(current);
        if direct > 0 {
            usize::try_from(direct).ok()
        } else if target >= self.first {
            let span = i128::from(self.last) - i128::from(self.first) + 1;
            usize::try_from(span + direct).ok()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PlaybackLoop {
    samples: AudioSampleLoop,
    frames: PlaybackFrameLoop,
}

impl PlaybackLoop {
    fn bind(
        samples: AudioSampleLoop,
        position: FramePosition,
        end_frame: i64,
    ) -> Result<Self, PlaybackError> {
        let rate = samples.start().rate();
        let grid = position.time_base;
        let terminal = TimelineTime::from_frame_position(FramePosition::new(end_frame, grid))
            .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
        let output_end =
            AudioSamplePosition::from_timeline_time(terminal, rate, AudioSampleRounding::Ceil)
                .map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
        let initial =
            audio_sample_position_at_phase_ns(timeline_frame_boundary_ns(position)?, rate)?;
        if samples.end().sample() > output_end.sample()
            || initial.sample() >= samples.end().sample()
        {
            return Err(PlaybackError::InvalidPlaybackLoop);
        }
        let frame_for_sample = |sample| {
            let numerator = i128::from(sample) * i128::from(grid.den);
            let denominator = i128::from(rate.hz()) * i128::from(grid.num);
            i64::try_from(numerator / denominator)
                .map_err(|_| PlaybackError::TransportArithmeticOverflow)
        };
        let frames = PlaybackFrameLoop {
            first: frame_for_sample(samples.start().sample())?,
            last: frame_for_sample(samples.end().sample() - 1)?,
        };
        if position.frame > frames.last {
            return Err(PlaybackError::InvalidPlaybackLoop);
        }
        Ok(Self { samples, frames })
    }
}

fn project_loop_phase(
    range: AudioSampleLoop,
    phase_ns: i128,
) -> Result<ProjectedPhase, PlaybackError> {
    const NS_PER_SECOND: i128 = 1_000_000_000;
    let start = i128::from(range.start().sample());
    let end = i128::from(range.end().sample());
    let rate = i128::from(range.start().rate().hz());
    let first_wrap_ns = end * NS_PER_SECOND / rate;
    if phase_ns < first_wrap_ns {
        return Ok(ProjectedPhase {
            position_ns: phase_ns,
            iteration: 0,
            until_wrap_ns: first_wrap_ns - phase_ns,
        });
    }

    // Device observations use floor(sample * ns / rate). Invert that grid
    // at the right edge of the represented nanosecond to include a sample
    // exactly at its published timestamp.
    let output_sample = phase_ns
        .checked_add(1)
        .and_then(|ns| ns.checked_mul(rate))
        .map(|numerator| (numerator - 1) / NS_PER_SECOND)
        .and_then(|sample| i64::try_from(sample).ok())
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let segment = range.segment_at(output_sample);
    let cycle_start = i128::from(output_sample) - (i128::from(segment.project_start) - start);
    let elapsed_ns = phase_ns - cycle_start * NS_PER_SECOND / rate;
    let cycle_length = end - start;
    let next_wrap_sample = i128::from(output_sample) + i128::from(segment.frames_until_wrap);
    let next_wrap_ns = next_wrap_sample * NS_PER_SECOND / rate;
    // An exact rational sample boundary belongs to the new video frame,
    // including when its ideal time lies between integral nanoseconds.
    let project_start_ns = audio_sample_position_ns_ceil(range.start())?;
    Ok(ProjectedPhase {
        position_ns: project_start_ns + elapsed_ns,
        iteration: 1 + (cycle_start - end) / cycle_length,
        until_wrap_ns: next_wrap_ns - phase_ns,
    })
}

fn audio_sample_position_at_phase_ns(
    phase_ns: i128,
    sample_rate: AudioSampleRate,
) -> Result<AudioSamplePosition, PlaybackError> {
    if phase_ns < 0 {
        return Err(PlaybackError::InvalidAudioClockPosition);
    }
    let numerator = phase_ns
        .checked_mul(i128::from(sample_rate.hz()))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let denominator = 1_000_000_000_i128;
    let quotient = numerator.div_euclid(denominator);
    let remainder = numerator.rem_euclid(denominator);
    let rounded = quotient
        .checked_add(i128::from(
            remainder.checked_mul(2).ok_or(PlaybackError::TransportArithmeticOverflow)?
                >= denominator,
        ))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let sample = i64::try_from(rounded).map_err(|_| PlaybackError::TransportArithmeticOverflow)?;
    Ok(AudioSamplePosition::new(sample, sample_rate))
}

pub(crate) fn timeline_position_ns_floor(value: FramePosition) -> Result<i128, PlaybackError> {
    validate_time_base(value.time_base)?;
    let numerator = i128::from(value.frame)
        .checked_mul(i128::from(value.time_base.num))
        .and_then(|value| value.checked_mul(1_000_000_000))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    Ok(numerator.div_euclid(i128::from(value.time_base.den)))
}

// The first integral nanosecond belonging to this authored frame. Using floor
// here and then lowering back to frame coordinates can select the predecessor.
fn timeline_frame_boundary_ns(value: FramePosition) -> Result<i128, PlaybackError> {
    validate_time_base(value.time_base)?;
    if value.frame < 0 {
        return Err(PlaybackError::NegativeTimelinePosition);
    }
    let numerator = i128::from(value.frame)
        .checked_mul(i128::from(value.time_base.num))
        .and_then(|value| value.checked_mul(1_000_000_000))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let denominator = value.time_base.den as i128;
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    quotient
        .checked_add(i128::from(remainder != 0))
        .ok_or(PlaybackError::TransportArithmeticOverflow)
}

fn timeline_frame_at_ns(nanos: i128, time_base: Rational) -> Result<i64, PlaybackError> {
    validate_time_base(time_base)?;
    if nanos < 0 {
        return Err(PlaybackError::NegativeTimelinePosition);
    }
    let denominator = i128::from(time_base.num)
        .checked_mul(1_000_000_000)
        .ok_or(PlaybackError::TransportArithmeticOverflow)?;
    let frame = nanos
        .checked_mul(i128::from(time_base.den))
        .ok_or(PlaybackError::TransportArithmeticOverflow)?
        / denominator;
    i64::try_from(frame).map_err(|_| PlaybackError::TransportArithmeticOverflow)
}

#[cfg(test)]
#[path = "playback_engine/tests.rs"]
mod tests;
