//! Deep realtime Audio Playback scheduling Module.

mod host_output_fader;
mod native_author;
mod native_reprepare;
use native_reprepare::NativeReprepareAdmission;
pub use native_reprepare::{
    AudioPcmNativeReprepareHandoff, AudioPcmNativeReprepareRefusal, AudioPcmNativeReprepareStatus,
};
mod native_child_settlement;
use native_child_settlement::ForeignOwnerRetirementTracker;
mod render_worker;
use render_worker::{
    retire_render_completion, spawn_render_owner_retirement_worker, spawn_render_worker,
    stop_initial_retirement_workers,
};
mod source_close;
mod state_entry;
use native_author::terminal_batch as author_batch;
pub use native_author::{
    AudioPcmNativeAuthorHandoff, AudioPcmNativeAuthorHandoffContinuity,
    AudioPcmNativeAuthorHandoffIntent, AudioPcmNativeAuthorHandoffMode,
    AudioPcmNativeAuthorHandoffOutcome, AudioPcmNativeAuthorHandoffRefusal,
    AudioPcmNativeAuthorHandoffStatus, AudioPcmNativeAuthorResumeKey,
    AudioPcmNativeAuthorTerminalBatchOutcome, AudioPcmNativeAuthorTerminalBatchStatus,
    AudioPcmNativeAuthorTerminalPrepareError,
};
pub use source_close::{
    AudioPcmSourceCloseStatus, AudioPcmSourceCloseTicket, AudioPcmSourceCloseVerification,
};
use state_entry::AuthorStateEntryPhase;

use crate::audio::{
    RealtimeAudioOutputActivation, RealtimeAudioOutputActivationOutcome,
    RealtimeAudioOutputControlError, RealtimeAudioOutputEnqueueError,
    RealtimeAudioOutputQuiescenceToken,
};
#[cfg(feature = "validation")]
use crate::audio_output::RealtimeAudioOutputRecycleError;
use crate::audio_output::{
    RealtimeAudioOutputEvent, RealtimeAudioOutputLossReason, RealtimeAudioOutputManager,
    RealtimeAudioOutputShutdownEvidence,
};
use crate::owner_lifetime::{abandon_io_error, dispose_canonical_or_abandon_opaque_panic_payload};
use crate::{
    AudioBuffer, RealtimeAudioOutputContract, RealtimeAudioOutputDeviceEvidence,
    RealtimeAudioOutputDeviceSelection, RealtimeAudioOutputOpenFailure,
    RealtimeAudioOutputSnapshot,
};
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use mondrian_audio_scheduling::RealtimeAudioThreadRole;
use mondrian_audio_scheduling::{
    AudioThreadSchedulingError, RealtimeAudioThreadEvidence, RealtimeAudioThreadExitEvidence,
    RealtimeAudioThreadLease,
};
use mondrian_core::work_revision::WorkRevisionSignal;
use mondrian_core::{
    AudioChannelLayout, AudioOwnerInstallationClaim, AudioOwnerInstallationError,
    AudioOwnerInstallationSource, AudioOwnerInstallationVerifier, AudioSamplePosition,
    AudioSampleRate, AudioTimeError, ExecutionCancellationToken,
};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::io;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering as AtomicOrdering};
use std::sync::{mpsc, Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use thiserror::Error;

// One poll consumes at most one output lifecycle event. That event can rotate
// once; a current-generation stateful failure or a newly observed sustained
// underrun can rotate once more, but no newly scheduled work is completed in
// the same poll. Reserving two rotations therefore covers every mutation path.
const MAX_GENERATION_ROTATIONS_PER_POLL: u64 = 2;
const RENDER_WORKER_TERMINAL_UNKNOWN: u8 = 0;
const RENDER_WORKER_TERMINAL_NORMAL: u8 = 1;
const RENDER_WORKER_TERMINAL_PANICKED: u8 = 2;
const RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED: u8 = 3;
const MAX_RETIRED_RENDER_OWNERS: usize = 256;
// One FIFO and serial worker; PCM cannot consume the reserved control frontier.
const MAX_PENDING_NATIVE_EDITOR_WORK: usize = 2;
const MAX_PENDING_NATIVE_WORK: usize = MAX_PENDING_NATIVE_EDITOR_WORK + 3;
const RENDER_WORKER_TERMINAL_SCHEDULING_UNCONFIRMED: u8 = 4;
/// Explicit producer stack reservation; native/CRT/kernel allocations are separate.
pub const AUDIO_PLAYBACK_PRODUCER_STACK_BYTES: usize = 2 * 1024 * 1024;

/// Native registration and restoration facts from the actual PCM producer.
/// These facts do not prove a render deadline, preroll or physical delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackProducerScheduling {
    /// No native registration was admitted by this execution owner.
    Unregistered,
    /// This platform currently uses ordinary scheduling; no native RT admission is claimed.
    OrdinaryPlatform {
        /// Actual compile-time target OS, not a guessed native task identity.
        platform: &'static str,
    },
    /// The actual producer entered its native scheduling scope; inspect its
    /// policy to distinguish MMCSS registration from inherited POSIX scheduling.
    Active(RealtimeAudioThreadEvidence),
    /// The producer confirmed native scope exit on its original physical thread.
    Restored(RealtimeAudioThreadExitEvidence),
    /// Entry or restoration failed; no qualified ordinary-state completion is claimed.
    Refused(AudioThreadSchedulingError),
}

/// Versioned scheduling policy for realtime Audio Playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPlaybackConfig {
    /// Output sample rate used by render and device Adapters.
    pub sample_rate: u32,
    /// Semantic render layout lowered to the concrete device Adapter.
    pub channel_layout: AudioChannelLayout,
    /// Maximum frames in one rendered PCM window.
    pub chunk_frames: usize,
    /// Queued frames required before callback consumption starts.
    pub preroll_frames: usize,
    /// Desired queued plus in-flight frames during playback.
    pub high_watermark_frames: usize,
    /// Maximum current-generation render windows admitted at once.
    pub max_in_flight: usize,
    /// Missing active-consumption frames required to enter underrun recovery.
    pub underrun_recovery_threshold_frames: u64,
    /// Consecutive stateful generation invalidations admitted before rendering is blocked.
    pub max_consecutive_render_recoveries: u32,
}

impl AudioPlaybackConfig {
    /// Product defaults: 48 kHz stereo, 80 ms chunks, 120 ms preroll, and 460 ms high watermark.
    pub const fn product_default() -> Self {
        Self {
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Stereo,
            chunk_frames: 3_840,
            preroll_frames: 5_760,
            high_watermark_frames: 22_080,
            max_in_flight: 8,
            underrun_recovery_threshold_frames: 960,
            max_consecutive_render_recoveries: 3,
        }
    }
}

/// Invalid Audio Playback scheduling policy.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackConfigError {
    /// Sample rate, channels, frame budgets, and in-flight capacity must be positive.
    #[error("audio playback configuration values must be positive")]
    ZeroValue,
    /// Preroll must fit inside the high watermark.
    #[error("audio playback preroll must not exceed the high watermark")]
    PrerollExceedsHighWatermark,
    /// Render windows and watermark must fit atomically in the fixed device queue.
    #[error("audio playback chunk and high watermark must fit the device queue")]
    ExceedsOutputCapacity,
    /// The configured render queue must fit in the bounded retirement handoff.
    #[error("audio playback in-flight capacity exceeds render-owner retirement capacity")]
    ExceedsRetirementCapacity,
}

/// Failure to create the realtime Audio Playback execution owner.
#[derive(Debug, Error)]
pub enum AudioPlaybackCreateError {
    /// The requested scheduling policy is not executable.
    #[error(transparent)]
    InvalidConfig(#[from] AudioPlaybackConfigError),
    /// The owned PCM render worker could not be created.
    #[error("failed to spawn Audio Playback render worker: {0}")]
    RenderWorkerSpawn(#[source] io::Error),
    /// The actual producer refused native scheduling before any PCM render work.
    #[error("Audio Playback producer scheduling admission failed: {0}")]
    ProducerScheduling(#[source] AudioThreadSchedulingError),
    /// The bounded foreign-render-owner retirement worker could not be created.
    #[error("failed to spawn Audio Playback render-owner retirement worker: {0}")]
    RenderRetirementWorkerSpawn(#[source] io::Error),
    /// The fixed complete-PCM retention owner could not be admitted/allocated.
    #[error(transparent)]
    RetainedPcm(#[from] crate::AudioRetainedPcmError),
}

/// Validation-only controlled-recycle request failure.
#[cfg(feature = "validation")]
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackValidationError {
    /// No concrete stream exists to recycle.
    #[error("no concrete realtime output stream is available")]
    OutputUnavailable,
    /// The requested generation is no longer the current concrete stream.
    #[error("expected stream generation {expected} but current generation is {actual}")]
    StreamGenerationMismatch { expected: u64, actual: u64 },
    /// The owned device worker cannot accept the recycle command.
    #[error("realtime audio device worker command channel is unavailable")]
    WorkerUnavailable,
    /// The selected test Adapter does not expose concrete-stream recycling.
    #[error("the current Audio Playback output Adapter does not support controlled recycle")]
    UnsupportedAdapter,
}

/// Failure while synchronously reclaiming Audio Playback workers.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackShutdownError {
    /// The render worker panicked before it could be joined.
    #[error("Audio Playback render worker panicked")]
    RenderWorkerPanicked,
    /// The concrete output-device lifecycle worker panicked.
    #[error("Audio Playback output-device worker panicked")]
    OutputWorkerPanicked,
    /// Shutdown was attempted from one of the workers it owns.
    #[error("Audio Playback could not synchronously join a worker from that same thread")]
    CurrentThreadDetachments,
    /// Lifetime worker accounting did not close despite no explicit panic.
    #[error("Audio Playback worker lifetime accounting did not close")]
    IncompleteWorkerClosure,
}

/// Synchronous lifetime closure evidence for Audio Playback workers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioPlaybackShutdownEvidence {
    /// Evidence schema version.
    pub schema_version: u32,
    /// PCM render workers successfully started over this owner lifetime.
    pub render_workers_started: u32,
    /// PCM render workers synchronously joined.
    pub render_workers_terminated: u32,
    /// Joined PCM render workers whose thread body panicked.
    pub render_worker_panics: u32,
    /// Opaque render-worker panic payloads deliberately abandoned.
    pub render_worker_owner_abandonments: u32,
    /// Joined render workers whose supervisor terminal stamp was absent or invalid.
    pub render_worker_terminal_evidence_missing: u32,
    /// PCM render workers detached because shutdown ran on that same thread.
    pub render_current_thread_detachments: u32,
    /// Dedicated foreign-render-owner retirement workers successfully started.
    pub render_retirement_workers_started: u32,
    /// Retirement workers synchronously joined after draining their bounded queue.
    pub render_retirement_workers_terminated: u32,
    /// Retirement workers whose supervised runtime panicked.
    pub render_retirement_worker_panics: u32,
    /// Opaque retirement-worker panic payloads deliberately abandoned.
    pub render_retirement_worker_owner_abandonments: u32,
    /// Joined retirement workers missing a valid supervisor terminal stamp.
    pub render_retirement_worker_terminal_evidence_missing: u32,
    /// Retirement workers detached because shutdown ran on that same thread.
    pub render_retirement_current_thread_detachments: u32,
    /// Concrete output-device lifecycle closure evidence.
    pub output: RealtimeAudioOutputShutdownEvidence,
    /// Foreign output/renderer owners whose shutdown or destructor panicked.
    pub foreign_owner_panics: u32,
    /// Foreign output/renderer owners or opaque payloads deliberately abandoned.
    pub foreign_owner_abandonments: u32,
    /// Deadline-bounded shutdown coordinators successfully created.
    pub shutdown_coordinators_started: u32,
    /// Deadline-bounded shutdown coordinators observed returned.
    pub shutdown_coordinators_terminated: u32,
    /// Shutdown coordinator creation failures.
    pub shutdown_coordinator_start_failures: u32,
    /// Shutdown coordinators that panicked before publishing a receipt.
    pub shutdown_coordinator_panics: u32,
    /// Shutdown coordinators still running at the shared deadline.
    pub shutdown_coordinator_timeouts: u32,
    /// Shutdown coordinators detached after the shared deadline.
    pub shutdown_coordinator_detachments: u32,
    /// Shutdown coordinator spawners that panicked before returning a handle.
    pub shutdown_coordinator_spawner_panics: u32,
    /// Audio/output owners or opaque payloads deliberately abandoned.
    pub shutdown_coordinator_owner_abandonments: u32,
    /// Whether complete render/output facts were available at the deadline.
    pub shutdown_resource_facts_complete_at_deadline: bool,
    /// Whether Audio Playback owner lifetime was unresolved at the deadline.
    pub shutdown_owner_lifetime_unresolved_at_deadline: bool,
}

impl AudioPlaybackShutdownEvidence {
    /// Current-schema clean evidence when no Audio Playback owner exists.
    pub const fn no_owner() -> Self {
        Self {
            schema_version: 3,
            render_workers_started: 0,
            render_workers_terminated: 0,
            render_worker_panics: 0,
            render_worker_owner_abandonments: 0,
            render_worker_terminal_evidence_missing: 0,
            render_current_thread_detachments: 0,
            render_retirement_workers_started: 0,
            render_retirement_workers_terminated: 0,
            render_retirement_worker_panics: 0,
            render_retirement_worker_owner_abandonments: 0,
            render_retirement_worker_terminal_evidence_missing: 0,
            render_retirement_current_thread_detachments: 0,
            output: RealtimeAudioOutputShutdownEvidence::no_worker_owner(),
            foreign_owner_panics: 0,
            foreign_owner_abandonments: 0,
            shutdown_coordinators_started: 0,
            shutdown_coordinators_terminated: 0,
            shutdown_coordinator_start_failures: 0,
            shutdown_coordinator_panics: 0,
            shutdown_coordinator_timeouts: 0,
            shutdown_coordinator_detachments: 0,
            shutdown_coordinator_spawner_panics: 0,
            shutdown_coordinator_owner_abandonments: 0,
            shutdown_resource_facts_complete_at_deadline: true,
            shutdown_owner_lifetime_unresolved_at_deadline: false,
        }
    }

    /// Whether both render and concrete-device workers closed exactly.
    pub const fn all_workers_terminated(self) -> bool {
        self.schema_version == 3
            && self.render_workers_started == self.render_workers_terminated
            && self.render_worker_panics == 0
            && self.render_worker_owner_abandonments == 0
            && self.render_worker_terminal_evidence_missing == 0
            && self.render_current_thread_detachments == 0
            && self.render_retirement_workers_started == self.render_retirement_workers_terminated
            && self.render_retirement_worker_panics == 0
            && self.render_retirement_worker_owner_abandonments == 0
            && self.render_retirement_worker_terminal_evidence_missing == 0
            && self.render_retirement_current_thread_detachments == 0
            && self.output.all_workers_terminated()
            && self.foreign_owner_panics == 0
            && self.foreign_owner_abandonments == 0
            && self.shutdown_coordinators_started == self.shutdown_coordinators_terminated
            && self.shutdown_coordinator_start_failures == 0
            && self.shutdown_coordinator_panics == 0
            && self.shutdown_coordinator_timeouts == 0
            && self.shutdown_coordinator_detachments == 0
            && self.shutdown_coordinator_spawner_panics == 0
            && self.shutdown_coordinator_owner_abandonments == 0
            && self.shutdown_resource_facts_complete_at_deadline
            && !self.shutdown_owner_lifetime_unresolved_at_deadline
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenderWorkerJoinOutcome {
    Terminated,
    Panicked,
    TerminalEvidenceMissing,
    CurrentThreadSkipped,
}

struct AudioPlaybackShutdownCoordinatorResult {
    evidence: AudioPlaybackShutdownEvidence,
    completed_at: Instant,
}

type AudioPlaybackShutdownTask =
    Box<dyn FnOnce() -> AudioPlaybackShutdownCoordinatorResult + Send + 'static>;

/// Failure to lower or advance one realtime Audio Playback sample coordinate.
///
/// Timeline-to-sample lowering belongs to the upstream transport boundary.
/// This Module accepts only exact resolved sample positions and rejects wrong
/// rates, negative samples, or unrepresentable advances before mutation.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackError {
    /// The retainable loop window descriptors could not be reserved.
    #[error("Audio Playback loop PCM reservation failed: {0}")]
    LoopPcmReservation(#[source] crate::AudioRetainedPcmError),
    /// The owned PCM render worker is no longer available.
    #[error("Audio Playback render execution is unavailable")]
    ExecutionUnavailable,
    /// A proved restart was not sent because the original bounded queue refused it.
    /// This terminal refusal retains the Source/HOLD without retrying installation.
    #[error("native restart queue admission refused: {0:?}")]
    NativeReprepareQueueRefused(AudioPcmNativeReprepareRefusal),
    /// Host fader publication needs a settled current Source and serial work.
    #[error("Host output fader publication requires settled audio work and native bindings")]
    HostOutputFaderBusy,
    /// A retained Host fader cannot publish over a different actual Source.
    #[error("Host output fader publication belongs to a different audio Source")]
    HostOutputFaderSourceChanged,
    /// The exact retained native attachment requires control-only cleanup.
    /// A normal seek/continuity entry cannot replace its still-retryable owner.
    #[error("native editor attachment cleanup is pending")]
    NativeEditorCleanupPending,
    /// A source-close admission blocks other execution/control entry.
    #[error("Audio Playback source-close admission is pending")]
    SourceClosePending,
    /// This ticket no longer describes the actual pending source-close operation.
    #[error("Audio Playback source-close ticket is superseded")]
    SourceCloseSuperseded,
    /// The exact source-close query has not succeeded. Its original error is retained.
    #[error("Audio Playback source-close admission is not closed")]
    SourceCloseNotClosed,
    /// A metadata-only renderer installation callback panicked before the swap.
    #[error("Audio Playback owner registration callback panicked")]
    OwnerRegistrationPanicked,
    /// The exact renderer registration or installation generation was refused.
    #[error(transparent)]
    OwnerInstallation(#[from] AudioOwnerInstallationError),
    /// The supplied sample position belongs to the wrong rate or overflowed.
    #[error("invalid Audio Playback sample anchor: {0}")]
    InvalidSampleAnchor(#[from] AudioTimeError),
    /// Realtime transport does not admit a negative sample anchor.
    #[error("Audio Playback sample anchor must be non-negative")]
    NegativeSampleAnchor,
    /// This target renderer admits a fresh generation only at its own origin.
    #[error("Audio Playback fresh entry requires {required:?}, got {actual:?}")]
    FreshEntryOriginMismatch {
        required: AudioSamplePosition,
        actual: AudioSamplePosition,
    },
    /// A generation or sample cursor could not advance without changing identity or phase.
    #[error("Audio Playback coordinate arithmetic overflow")]
    CoordinateOverflow,
    /// The concrete stream rate differs from the validated render contract.
    #[error("realtime output sample rate {actual} does not match Audio Playback rate {expected}")]
    OutputSampleRateMismatch { expected: u32, actual: u32 },
    /// The concrete output Adapter exposes a different semantic speaker layout.
    #[error("realtime output layout {actual} does not match Audio Playback layout {expected}")]
    OutputChannelLayoutMismatch {
        expected: AudioChannelLayout,
        actual: AudioChannelLayout,
    },
    /// The low-frequency negotiation evidence and callback snapshot disagree.
    #[error("realtime output negotiation contract changed before publication")]
    OutputNegotiationEvidenceMismatch {
        selected: RealtimeAudioOutputContract,
        observed: RealtimeAudioOutputContract,
    },
    /// Callback-control or exact output trimming failed closed.
    #[error(transparent)]
    OutputControl(#[from] RealtimeAudioOutputControlError),
    /// Exact hidden-preroll catch-up cannot fit the physical output queue.
    #[error(
        "hidden preroll needs {skip_frames} catch-up plus {preroll_frames} preroll frames, exceeding output capacity {capacity_frames}"
    )]
    HiddenPrerollExceedsOutputCapacity {
        skip_frames: usize,
        preroll_frames: usize,
        capacity_frames: usize,
    },
    /// Active callback evidence existed without its exact sample anchor.
    #[error("active realtime output has no exact media sample anchor")]
    ActiveOutputMissingMediaAnchor,
    /// A concrete inactive stream was not paired with its quiescence contract.
    #[error("inactive realtime output has no callback quiescence token")]
    MissingQuiescenceToken,
}

/// Validate an already-resolved Audio Playback sample anchor without mutation.
///
/// This is a pure contract check for unavailable-execution wrappers. It never
/// lowers author time: the upstream transport remains the sole authority that
/// converts timeline coordinates into [`AudioSamplePosition`].
pub fn validate_audio_playback_anchor(
    anchor: AudioSamplePosition,
    expected_sample_rate: u32,
) -> Result<(), AudioPlaybackError> {
    let expected_rate = AudioSampleRate::new(expected_sample_rate)?;
    if anchor.rate() != expected_rate {
        return Err(AudioTimeError::RateMismatch {
            left: anchor.rate().hz(),
            right: expected_rate.hz(),
        }
        .into());
    }
    if anchor.sample() < 0 {
        return Err(AudioPlaybackError::NegativeSampleAnchor);
    }
    Ok(())
}

/// Exact PCM window requested at the render Adapter Seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPcmRenderRequest {
    /// Consumer-declared logical activity for this window, independent of device
    /// consumption or realtime/offline scheduling. None means not supplied.
    pub transport_activity: Option<mondrian_core::TimelineTransportActivity>,
    /// First timeline-media sample frame in the window.
    pub start_sample: i64,
    /// The frozen loop and its unwrapped output coordinate, when looping.
    pub loop_position: Option<AudioPcmLoopPosition>,
    /// Exact number of output frames required.
    pub frame_count: usize,
    /// Required output sample rate.
    pub sample_rate: u32,
    /// Required semantic output layout and interleaving order.
    pub channel_layout: AudioChannelLayout,
    /// Explicit generation entry or exact continuation selected by Playback.
    pub continuity: AudioPcmContinuity,
}

/// Position of one PCM window on the continuous output grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPcmLoopPosition {
    /// The immutable sample loop selected by Playback.
    pub range: mondrian_core::AudioSampleLoop,
    /// Unwrapped start of this window in the device queue.
    pub output_start_sample: i64,
}

impl AudioPcmRenderRequest {
    /// Physical PCM queue position. The ordinary render grid is unwrapped.
    pub const fn output_start_sample(self) -> i64 {
        match self.loop_position {
            Some(position) => position.output_start_sample,
            None => self.start_sample,
        }
    }
}

/// Playback-owned render generation identity carried through the PCM Adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AudioPcmRenderGeneration(u64);

impl AudioPcmRenderGeneration {
    /// Construct one Playback-owned generation identity.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Return the numeric identity for cross-module evidence correlation.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// State-domain operation attached to one exact PCM window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPcmContinuity {
    /// First window of a fresh render generation.
    Enter(AudioPcmRenderGeneration),
    /// Exact next window in the current render generation.
    Continue(AudioPcmRenderGeneration),
    /// The project coordinate wrapped while the output queue stayed continuous.
    Wrap(AudioPcmRenderGeneration),
}

impl AudioPcmContinuity {
    /// Generation shared by both operations.
    pub const fn generation(self) -> AudioPcmRenderGeneration {
        match self {
            Self::Enter(generation) | Self::Continue(generation) | Self::Wrap(generation) => {
                generation
            }
        }
    }
}

/// Cross-window state contract declared by a PCM renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPcmContinuityModel {
    /// Every window can be evaluated independently, so one failure may be
    /// replaced with exact-duration silence without poisoning later windows.
    IndependentWindows,
    /// Admitted windows mutate generation-owned history. Any failure requires
    /// the whole generation to be invalidated and explicitly re-entered.
    GenerationState,
    /// Generation-owned history whose fresh Enter requires this exact origin.
    /// Contiguous Continue windows may advance beyond it within the generation.
    GenerationStateFromOrigin(AudioSamplePosition),
}

impl AudioPcmContinuityModel {
    fn validate_fresh_entry(self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        if let Self::GenerationStateFromOrigin(required) = self
            && anchor != required
        {
            return Err(AudioPlaybackError::FreshEntryOriginMismatch { required, actual: anchor });
        }
        Ok(())
    }
}

/// Scheduler action after a stateful render generation is invalidated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRenderRecoveryDisposition {
    /// A fresh generation will enter at the authoritative Playback position.
    Reprime,
    /// Entry is unavailable or the retry budget is exhausted; explicit entry is required.
    Blocked,
}

/// Complete PCM or a retained native lifecycle request, with no string authority.
#[derive(Debug)]
pub enum AudioPcmRenderOutcome {
    /// Complete exact-layout PCM accepted under its admitted contract.
    Rendered(AudioBuffer),
    /// Legal native pending request; no PCM was consumed or partially published.
    DeferredForReprepare(mondrian_core::NativeAudioReprepareNotice),
    /// No PCM was processed because this exact installed editor needs frame cleanup.
    DeferredForEditorCleanup(mondrian_core::NativeAudioEditorTarget),
    /// No PCM was consumed while the exact retained author batch awaits Plan/Ack.
    DeferredForNativeAuthor {
        /// The installed occurrence holding the native author batch.
        target: Box<mondrian_core::NativeAudioEditorTarget>,
        /// True if the renderer deferred the requested Enter before it committed.
        entry_pending: bool,
    },
}

/// Outcome of native binding work on the already-installed PCM renderer.
/// It never changes the DSP graph, author state, transport or Undo history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPcmNativeOwnerBindingStatus {
    /// Current actual Runtime published its exact same-child binding records.
    Ready,
    /// DSP remains installed, but native editor ownership is unavailable.
    Unavailable(AudioPcmNativeOwnerBindingRefusal),
}

/// Typed refusal of editor ownership without classifying valid PCM as failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPcmNativeOwnerBindingRefusal {
    /// Renderer does not implement canonical native owner binding.
    UnsupportedAdapter,
    /// The installed root or exact object changed before publication.
    Superseded,
    /// The same render-generation cancellation closed this work.
    Cancelled,
    /// Actual native binding preparation failed; no prepared record is visible.
    ProcessorRejected,
    /// The one serial worker cannot accept the control work.
    WorkerUnavailable,
}

/// Typed diagnostic-control refusal; it never invalidates an otherwise valid PCM graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioNativeObservationPollRefusal {
    /// The actual render-generation cancellation closed this work before polling.
    Cancelled,
    /// The actual format adapter rejected or failed its observation operation.
    ProcessorRejected,
    /// Current slot installation source could not provide coherent metadata.
    InstallationUnavailable,
}

/// Adapter Interface used by Audio Playback to render timeline PCM.
///
/// Implementations may decode and mix, but must return exactly the requested
/// rate, channels, and frame count. Independent-window errors become
/// same-duration silence; generation-state errors invalidate all work in that
/// generation. The continuity contract is installed explicitly alongside the
/// renderer, so this foreign execution trait has no second contract authority.
/// Both paths emit structured evidence and never shift media time.
pub trait AudioPcmRenderer: Send + Sync + 'static {
    /// Observe this complete renderer's native child ownership domain.
    ///
    /// Success means every owned execution path either forwards to its actual
    /// child owner or is explicitly known to own no native child. This aggregate
    /// result is not a per-child registration or a DSP/Source admission grant.
    /// Missing forwarding makes shutdown evidence unavailable without changing
    /// the renderer's existing execution permission.
    fn bind_native_child_settlement(
        &self,
        _registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        Err(mondrian_core::NativeChildSettlementError::Unavailable)
    }

    /// Read-only native diagnostics capability captured before trait erasure.
    /// This does not perform a native poll or create editor/author permission.
    fn native_observations_supported(&self) -> bool {
        false
    }

    /// Drain one bounded actual source on the same serial render/control worker.
    /// A priority target identifies the installed source blocking a PCM window.
    /// The returned immutable completion never substitutes, resets or resumes PCM.
    fn poll_native_observations(
        &self,
        _priority: Option<&mondrian_core::NativeAudioEditorTarget>,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<mondrian_core::NativeAudioObservationBatch>> {
        Ok(None)
    }

    /// Query presentation labels from the actual installed processor.
    fn query_native_port_names(
        &self,
        _query: mondrian_core::NativeAudioPortNamesQuery,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<mondrian_core::NativeAudioPortNamesObservation>> {
        Ok(None)
    }

    /// Validate the actual native author source on the original serial worker.
    /// This must not drain callbacks, acknowledge a delivery or change DSP state.
    /// Success is a current observation, not an atomic seal against later callbacks.
    fn validate_native_author_source_closed(
        &self,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmSourceCloseVerification> {
        Err(source_close::refusal(
            "renderer does not support native author source-closed validation",
        ))
    }

    /// Read only the actual currently owned Runtime's registration.
    /// Same-Arc Runtime replacement must return its fresh exact verifier; no
    /// cached previous registration or current-owner fallback is permitted.
    fn owner_installation_verifier(&self) -> Option<AudioOwnerInstallationVerifier> {
        None
    }

    /// Bind one read-only registration to this exact Runtime before slot install.
    /// This metadata seam performs no native calls or object lifecycle work.
    /// Returning false declares no native owner consumer; unrelated replacement
    /// of an already-bound Runtime's verifier must be refused.
    fn bind_owner_installation(
        &self,
        _verifier: AudioOwnerInstallationVerifier,
    ) -> Result<bool, AudioOwnerInstallationError> {
        Ok(false)
    }

    /// Prepare and publish exact native bindings on the sole serial render worker.
    /// A failed/unsupported binding leaves the valid DSP graph installed and
    /// provides no editor lease. Each record checks the actual child/object and
    /// current claim again before publication; queued metadata is not authority.
    fn install_native_owner_bindings(
        &self,
        _claim: &AudioOwnerInstallationClaim,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmNativeOwnerBindingStatus> {
        Ok(AudioPcmNativeOwnerBindingStatus::Unavailable(
            AudioPcmNativeOwnerBindingRefusal::UnsupportedAdapter,
        ))
    }

    /// Query one selected parameter on the existing serial native owner. This
    /// presentation control neither drains callbacks nor grants author values.
    fn query_native_parameter(
        &self,
        _query: &mondrian_core::NativeAudioParameterQuery,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<mondrian_core::NativeAudioParameterQueryOutcome> {
        Ok(mondrian_core::NativeAudioParameterQueryOutcome::Refused(
            mondrian_core::NativeAudioParameterQueryRefusal::UnsupportedAdapter,
        ))
    }

    /// Execute a closed editor intent on the existing serial render worker.
    /// Address facts are not authority: the actual current Runtime must compare
    /// its installed opaque binding and actual native object before SDK work.
    fn control_native_editor(
        &self,
        _intent: mondrian_core::NativeAudioEditorControlIntent,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<mondrian_core::NativeAudioEditorControlOutcome> {
        Ok(mondrian_core::NativeAudioEditorControlOutcome::Refused(
            mondrian_core::NativeAudioEditorControlRefusal::UnsupportedAdapter,
        ))
    }

    /// Submit an editor intent once. None retains that renderer's in-flight
    /// open, which the serial worker must poll before joined-owner controls.
    fn begin_native_editor_control(
        &self,
        intent: mondrian_core::NativeAudioEditorControlIntent,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<mondrian_core::NativeAudioEditorControlOutcome>> {
        self.control_native_editor(intent, cancellation).map(Some)
    }

    /// Poll the accepted operation, including teardown after cancellation.
    fn poll_native_editor_control(
        &self,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<mondrian_core::NativeAudioEditorControlOutcome>> {
        Ok(Some(
            mondrian_core::NativeAudioEditorControlOutcome::Refused(
                mondrian_core::NativeAudioEditorControlRefusal::UnsupportedAdapter,
            ),
        ))
    }

    /// Render one exact timeline-media window.
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome>;
}

/// Transport permission presented to the Audio Playback Module on each poll.
///
/// The variants deliberately separate filling PCM from allowing the output
/// callback to consume it. In particular, video/startup `Priming` maps to
/// [`Self::Preroll`], so a slow first frame cannot start audio early and then
/// force a generation-resetting phase correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackMode {
    /// Do not schedule new PCM and keep device consumption disabled.
    Idle,
    /// A replacement source is pending. Poll device and control events while
    /// keeping the retired source suspended.
    AwaitingSource,
    /// Render and queue PCM, but do not permit device consumption yet.
    Preroll,
    /// Render PCM and permit activation once the preroll watermark is met.
    Consume,
}

impl AudioPlaybackMode {
    const fn renders_pcm(self) -> bool {
        matches!(self, Self::Preroll | Self::Consume)
    }

    const fn permits_consumption(self) -> bool {
        matches!(self, Self::Consume)
    }
}

/// Runtime Audio Playback condition exposed to callers and headless harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPlaybackState {
    /// The PCM render execution owner could not be created; transport may use
    /// Synthetic Clock Master but no audio work is admitted.
    ExecutionUnavailable,
    /// No concrete output stream is currently available.
    DeviceUnavailable,
    /// Output exists but transport is not consuming PCM.
    Idle,
    /// Playback has no timeline PCM Adapter configured.
    WaitingForSource,
    /// Current generation is filling preroll or is ready but not yet permitted to consume.
    Prerolling,
    /// Output or state continuity failed and fresh-generation preroll is active.
    Recovering,
    /// Native child is retained pending canonical nonRT reprepare installation.
    RepreparePending,
    /// The exact installed editor needs control-only host-frame cleanup.
    EditorCleanupPending,
    /// Cleanup completed, but explicit Play/seek must start fresh continuity.
    EditorCleanupCompletePaused,
    /// Same Session/PCM generation is waiting for exact native author Plan/Ack.
    NativeAuthorPending,
    /// Fresh entry is unavailable or generation failures exhausted the retry policy.
    RenderBlocked,
    /// Callback consumption is active for a preroll-qualified generation.
    Active,
}

/// Frozen evidence for the most recently destroyed concrete output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioOutputLossSnapshot {
    /// Typed retirement reason.
    pub reason: RealtimeAudioOutputLossReason,
    /// Callback evidence captured only after the CPAL stream was destroyed.
    pub final_output: RealtimeAudioOutputSnapshot,
    /// Exact sample anchor paired with that stream's active interval.
    pub final_media_anchor: Option<AudioSamplePosition>,
}

/// Fixed-size aggregate retained beyond transient lifecycle events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioOutputLifecycleDiagnostics {
    /// Number of concrete streams installed in this Audio Playback owner.
    pub opened_count: u64,
    /// Number of post-drop frozen loss records observed.
    pub lost_count: u64,
    /// Losses requested by the validation-only recycle seam.
    pub controlled_recycle_count: u64,
    /// Losses caused by concrete backend failure.
    pub backend_loss_count: u64,
    /// Losses whose callback deactivation token could not be allocated.
    pub deactivation_failed_count: u64,
    /// Losses caused by a successful new system-default identity observation.
    pub default_device_change_count: u64,
    /// Losses caused by a latest-wins explicit device-selection update.
    pub device_selection_change_count: u64,
    /// Most recently installed concrete stream generation.
    pub last_opened_generation: Option<u64>,
    /// Most recently destroyed concrete stream generation.
    pub last_lost_generation: Option<u64>,
    /// Frozen evidence for the most recent concrete loss.
    pub last_loss: Option<AudioOutputLossSnapshot>,
}

/// Completion of one explicit asynchronous presentation query. Cancellation is
/// ordinary completion, independent of native failure or Source retirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioNativeParameterQueryCompletion {
    /// Actual result from the current installed renderer.
    Completed(mondrian_core::NativeAudioParameterQueryOutcome),
    /// The original work was cancelled; no presentation is published.
    Cancelled,
}

/// Identity of the installed source and render generation that produced labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioNativePortNamesSource {
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    generation: u64,
    installation_generation: std::num::NonZeroU64,
}

/// Structured lifecycle and render evidence emitted by one poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioPlaybackEvent {
    /// A concrete output stream opened and the render generation was reset.
    DeviceOpened {
        stream_generation: u64,
        evidence: RealtimeAudioOutputDeviceEvidence,
    },
    /// A concrete output stream was destroyed and its callback evidence frozen.
    DeviceLost {
        reason: RealtimeAudioOutputLossReason,
        final_output: RealtimeAudioOutputSnapshot,
        final_media_anchor: Option<AudioSamplePosition>,
    },
    /// One open attempt failed and will be retried.
    DeviceOpenFailed {
        retry_after: Duration,
        failure: RealtimeAudioOutputOpenFailure,
    },
    /// The owned concrete-device lifecycle worker could not be created.
    DeviceWorkerStartFailed { reason: String },
    /// The owned concrete-device lifecycle worker exited without shutdown.
    DeviceWorkerStoppedUnexpectedly { reason: String },
    /// The owned PCM render worker exited without an explicit shutdown.
    ///
    /// Audio Playback becomes execution-unavailable and admits no further
    /// render work after publishing this event.
    RenderWorkerStoppedUnexpectedly { reason: String },
    /// A render failed or violated its PCM contract; exact-duration silence was queued.
    RenderSubstitutedWithSilence {
        generation: u64,
        start_sample: i64,
        reason: String,
    },
    /// Stateful rendering failed, so no PCM from that generation remains valid.
    RenderGenerationInvalidated {
        /// Generation whose state history was invalidated.
        failed_generation: u64,
        /// Fresh generation allocated at `restart_anchor`; admitted only when
        /// `disposition` is [`AudioRenderRecoveryDisposition::Reprime`].
        restart_generation: u64,
        /// Output position of the window at which the failure was observed.
        failed_start_sample: i64,
        /// Authoritative timeline position selected for fresh preroll.
        restart_anchor: AudioSamplePosition,
        /// Final output observation captured before deactivation, when present.
        final_output: Option<RealtimeAudioOutputSnapshot>,
        /// Media anchor paired with `final_output`, when a source was still bound.
        final_media_anchor: Option<AudioSamplePosition>,
        /// Structured renderer or PCM-contract failure.
        reason: String,
        /// Whether Playback will retry or now requires an explicit reprime.
        disposition: AudioRenderRecoveryDisposition,
    },
    /// A legal native request deferred the next root window; no render fault occurred.
    NativeReprepareRequired {
        /// Generation admitted before the pending boundary.
        previous_generation: u64,
        /// Quiesced replacement generation, blocked pending canonical installation.
        pending_generation: u64,
        /// Exact output position of the deferred window.
        start_sample: i64,
        /// Canonical anchor retained for subsequent explicit owner installation.
        restart_anchor: AudioSamplePosition,
        /// Final physical output observation before quiescence.
        final_output: Option<RealtimeAudioOutputSnapshot>,
        /// Anchor paired with the final physical output observation.
        final_media_anchor: Option<AudioSamplePosition>,
        /// Actual typed native request; diagnostic identity is not mutation authority.
        notice: mondrian_core::NativeAudioReprepareNotice,
    },
    /// Original serial restart work produced a resource result. This does not
    /// acknowledge output callbacks, enter DSP or resume transport.
    NativeReprepareObserved {
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        generation: u64,
        status: AudioPcmNativeReprepareStatus,
    },
    /// The retained pending source's exact output deactivation was acknowledged.
    /// This event provides final callback evidence, never permission to resume PCM.
    NativeReprepareOutputQuiesced {
        /// Still blocked render generation whose output was retired.
        pending_generation: u64,
        /// Coherent snapshot after exact software callback quiescence, if available.
        final_output: Option<RealtimeAudioOutputSnapshot>,
        /// Old activation media anchor paired with that snapshot.
        final_media_anchor: Option<AudioSamplePosition>,
    },
    /// Non-RT native binding completed for the current installed Source.
    /// This evidence never grants author permission or resumes transport.
    NativeOwnerBindingsObserved {
        /// Current renderer materialization.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Work generation when binding was scheduled; may precede current PCM after suspension.
        generation: u64,
        /// Separate editor readiness; valid PCM has not been rolled back.
        status: AudioPcmNativeOwnerBindingStatus,
    },
    /// Actual bounded diagnostic completion for the current renderer generation.
    /// No message grants author permission or changes the DSP lifecycle.
    NativeDiagnosticsObserved {
        /// Exact current renderer materialization.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Media generation admitted on the one serial worker.
        generation: u64,
        /// Authenticated source and exact retained bytes, moved without another store.
        batch: Box<mondrian_core::NativeAudioDiagnosticBatch>,
    },
    /// Same actual view target transition, admitted on the single completion.
    /// This metadata refresh never calls SDK code or opens a rebuilt view.
    NativeEditorAttachmentObserved {
        /// Exact current renderer admitted by Media.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Actual Media work generation.
        generation: u64,
        /// Private-owner observation, not a permission capability.
        observation: Box<mondrian_core::NativeAudioEditorAttachmentObservation>,
    },
    /// Same-owner transient parameter facts from the one observation completion.
    NativeParameterObservationsObserved {
        /// Exact current renderer materialization admitted by Media.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Actual current Media work generation.
        generation: u64,
        /// Exact installed target and native incarnation; no author writes.
        observation: Box<mondrian_core::NativeAudioParameterObservation>,
    },
    /// Complete ordered author source facts on the same observation completion.
    /// This is not author permission: the actual Hosted record retains this
    /// exact shared proposal until Session/Plan installation/native Ack accept it.
    /// Next exact PCM window was not entered; existing complete PCM remains owned.
    NativeAuthorPending {
        /// Actual retained editor address at the author barrier.
        target: mondrian_core::NativeAudioEditorTarget,
        /// Output position of the first window rejected before DSP.
        start_sample: i64,
        /// Media generation retained without a new Enter.
        generation: u64,
    },
    NativeAuthorProposalObserved {
        /// Actual renderer admitted by the current private installation claim.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Actual Media work generation; no author generation is inferred.
        generation: u64,
        /// Exact retained actual-source payload, not a reconstructed callback.
        proposal: Box<mondrian_core::NativeAudioAuthorProposal>,
    },
    /// Output retirement required by an actual retained-tree state-entry policy.
    NativeAuthorStateEntryRequired {
        previous_generation: u64,
        pending_generation: u64,
        final_output: Option<RealtimeAudioOutputSnapshot>,
        final_media_anchor: Option<AudioSamplePosition>,
    },
    /// Actual output token and original serial PCM work are retired.
    NativeAuthorStateEntryOutputQuiesced {
        pending_generation: u64,
        final_output: Option<RealtimeAudioOutputSnapshot>,
        final_media_anchor: Option<AudioSamplePosition>,
    },
    /// Display labels for one occurrence from the current installed source.
    NativePortNamesObserved {
        source: AudioNativePortNamesSource,
        locator: mondrian_core::NativeAudioEditorLocator,
        observation: Option<Box<mondrian_core::NativeAudioPortNamesObservation>>,
    },
    /// Native observation control could not complete; PCM validity is independent.
    NativeObservationPollRefused {
        /// Current renderer materialization.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Current Media generation.
        generation: u64,
        /// Explicit cancellation or adapter refusal, never a render fault.
        reason: AudioNativeObservationPollRefusal,
    },
    /// Producer-owned complete preparation; only immutable anchor/key cross UI.
    NativeAuthorTerminalBatchPrepared {
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        generation: u64,
        proposal: Box<mondrian_core::NativeAudioAuthorProposal>,
        key: AudioPcmNativeAuthorResumeKey,
    },
    /// Historical result for the exact parked/resumed terminal frontier.
    NativeAuthorTerminalBatchObserved {
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        generation: u64,
        proposal: Box<mondrian_core::NativeAudioAuthorProposal>,
        key: AudioPcmNativeAuthorResumeKey,
        status: AudioPcmNativeAuthorTerminalBatchStatus,
    },
    /// Same-source author Plan plus native acknowledgement settled on the serial worker.
    NativeAuthorHandoffObserved {
        /// Actual source renderer materialization.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Exact Media generation admitted at completion.
        generation: u64,
        /// Shared exact retained proposal, never a reconstructed public revision.
        proposal: Box<mondrian_core::NativeAudioAuthorProposal>,
        /// Historical install/ack result and current-owner admission.
        status: AudioPcmNativeAuthorHandoffStatus,
    },
    /// Completion of one parent-ticketed explicit query on the serial worker.
    NativeParameterQueryCompleted {
        /// Parent UI request serial; never sent to the native child.
        ticket: std::num::NonZeroU64,
        /// Actual current renderer materialization.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Original Media work generation.
        generation: u64,
        /// Exact selected installed target and canonical schema identity.
        query: mondrian_core::NativeAudioParameterQuery,
        /// Ordinary cancellation or the original bounded query result.
        completion: AudioNativeParameterQueryCompletion,
    },
    /// Actual native editor control evidence from the same serial worker.
    /// Open requires the current install; Close also admits the retained actual
    /// attachment through Runtime. Neither authorizes callbacks or history.
    NativeEditorObserved {
        /// Actual current renderer materialization.
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        /// Same Media work generation.
        generation: u64,
        /// Exact submitted address and closed operation.
        intent: mondrian_core::NativeAudioEditorControlIntent,
        /// Actual operation evidence or an explicit refusal.
        outcome: mondrian_core::NativeAudioEditorControlOutcome,
    },
    /// Root preflight retained the exact instance before any next-window DSP.
    NativeEditorCleanupRequired {
        /// Media generation before the hold.
        previous_generation: u64,
        /// Exact retained control generation.
        pending_generation: u64,
        /// First unprocessed sample of the deferred window.
        start_sample: i64,
        /// Current exact transport anchor; no new author time is invented.
        restart_anchor: AudioSamplePosition,
        /// Last physical callback observation before output deactivation.
        final_output: Option<RealtimeAudioOutputSnapshot>,
        /// Media anchor paired with the physical observation.
        final_media_anchor: Option<AudioSamplePosition>,
        /// Read-only exact target admitted by the sole installed Runtime.
        target: mondrian_core::NativeAudioEditorTarget,
    },
    /// Original PCM work settled and the exact output token is quiescent.
    NativeEditorCleanupOutputQuiesced {
        /// Same retained generation.
        pending_generation: u64,
        /// Exact current target, not a new installed-owner grant.
        target: mondrian_core::NativeAudioEditorTarget,
        /// Final callback observation after quiescence.
        final_output: Option<RealtimeAudioOutputSnapshot>,
        /// Old activation anchor paired with that observation.
        final_media_anchor: Option<AudioSamplePosition>,
    },
    /// Same-object frame cleanup and output finalization completed as paused.
    NativeEditorCleanupReadyPaused {
        /// Current held generation, which never processed new PCM.
        pending_generation: u64,
        /// Exact target whose actual native frame was cleaned.
        target: mondrian_core::NativeAudioEditorTarget,
    },
    /// New callback starvation was observed but may remain below recovery policy.
    UnderrunObserved {
        stream_generation: u64,
        delta_frames: u64,
        interval_total_frames: u64,
    },
    /// Missing frames reached policy; output was deactivated and reprime began.
    UnderrunRecoveryStarted {
        stream_generation: u64,
        missing_frames: u64,
        threshold_frames: u64,
        final_output: RealtimeAudioOutputSnapshot,
        final_media_anchor: AudioSamplePosition,
    },
}

/// Immutable Audio Playback state after one non-blocking poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPlaybackSnapshot {
    /// Current render generation.
    pub generation: u64,
    /// Current-generation windows executing or queued on the render worker.
    pub in_flight: usize,
    /// First output sample frame not yet admitted to the render worker.
    pub next_start_sample: i64,
    /// Exact media time corresponding to active-consumption frame zero.
    pub media_anchor: Option<AudioSamplePosition>,
    /// Whether the current generation has met the activation preroll requirement.
    /// This does not imply that device consumption is currently permitted or active.
    pub activation_preroll_satisfied: bool,
    /// Current high-level Audio Playback condition.
    pub state: AudioPlaybackState,
    /// Concrete output callback evidence, when a device exists.
    pub output: Option<RealtimeAudioOutputSnapshot>,
    /// Current-generation render failures replaced by exact-duration silence.
    pub render_substitution_count: u64,
    /// Number of stateful render failures that invalidated and restarted a generation.
    pub render_generation_recovery_count: u64,
    /// Old-generation completions discarded before reaching the output queue.
    pub stale_completion_count: u64,
    /// Queued render windows canceled synchronously by generation invalidation.
    pub canceled_render_count: u64,
    /// Missing frames accumulated in the current active interval.
    pub active_interval_underrun_frames: u64,
    /// Number of sustained-underrun reprime cycles.
    pub underrun_recovery_count: u64,
    /// Retained concrete-stream lifecycle evidence.
    pub output_lifecycle: AudioOutputLifecycleDiagnostics,
}

impl AudioPlaybackSnapshot {
    /// Construct the explicit snapshot used when no Audio Playback execution
    /// owner could be created.
    pub const fn execution_unavailable() -> Self {
        Self {
            generation: 0,
            in_flight: 0,
            next_start_sample: 0,
            media_anchor: None,
            activation_preroll_satisfied: false,
            state: AudioPlaybackState::ExecutionUnavailable,
            output: None,
            render_substitution_count: 0,
            render_generation_recovery_count: 0,
            stale_completion_count: 0,
            canceled_render_count: 0,
            active_interval_underrun_frames: 0,
            underrun_recovery_count: 0,
            output_lifecycle: AudioOutputLifecycleDiagnostics {
                opened_count: 0,
                lost_count: 0,
                controlled_recycle_count: 0,
                backend_loss_count: 0,
                deactivation_failed_count: 0,
                default_device_change_count: 0,
                device_selection_change_count: 0,
                last_opened_generation: None,
                last_lost_generation: None,
                last_loss: None,
            },
        }
    }
}

/// Result of advancing Audio Playback without blocking the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPlaybackPoll {
    /// State after lifecycle, completion, scheduling, and activation work.
    pub snapshot: AudioPlaybackSnapshot,
    /// Ordered evidence observed during this poll.
    pub events: Vec<AudioPlaybackEvent>,
}

enum RenderWork {
    NativeReprepare(Box<native_reprepare::NativeReprepareWork>),
    Pcm(PcmRenderWork),
    NativeEditor(Box<NativeEditorWork>),
    NativeParameterQuery(Box<NativeParameterQueryWork>),
    NativeObservations(NativeObservationWork),
    NativeAuthorHandoff(Box<native_author::NativeAuthorHandoffWork>),
    NativeOwnerBindings(NativeOwnerBindingWork),
}

struct NativeParameterQueryPending {
    ticket: std::num::NonZeroU64,
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    query: mondrian_core::NativeAudioParameterQuery,
}
struct NativeParameterQueryWork {
    ticket: std::num::NonZeroU64,
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    renderer: Arc<dyn AudioPcmRenderer>,
    claim: AudioOwnerInstallationClaim,
    cancellation: ExecutionCancellationToken,
    query: mondrian_core::NativeAudioParameterQuery,
}

struct NativeParameterQueryCompletion {
    ticket: std::num::NonZeroU64,
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    installed_generation: std::num::NonZeroU64,
    cancellation: ExecutionCancellationToken,
    query: mondrian_core::NativeAudioParameterQuery,
    completion: AudioNativeParameterQueryCompletion,
}

struct NativeEditorWork {
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    renderer: Arc<dyn AudioPcmRenderer>,
    claim: AudioOwnerInstallationClaim,
    cancellation: ExecutionCancellationToken,
    intent: mondrian_core::NativeAudioEditorControlIntent,
}

enum NativeObservationOperation {
    Poll(Option<Box<mondrian_core::NativeAudioEditorTarget>>),
    PortNames(Box<mondrian_core::NativeAudioPortNamesQuery>),
    SourceClosed(AudioPcmSourceCloseTicket),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeObservationSchedule {
    Ready,
    After(Instant),
    Observe(mondrian_core::NativeAudioEditorTarget),
}

struct NativeObservationWork {
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    renderer: Arc<dyn AudioPcmRenderer>,
    cancellation: ExecutionCancellationToken,
    installation_generation: Option<std::num::NonZeroU64>,
    operation: NativeObservationOperation,
}

struct NativeOwnerBindingWork {
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    renderer: Arc<dyn AudioPcmRenderer>,
    claim: AudioOwnerInstallationClaim,
    verifier: AudioOwnerInstallationVerifier,
    cancellation: ExecutionCancellationToken,
}

struct PcmRenderWork {
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    request: AudioPcmRenderRequest,
    // Origin stays with the prepared Source; work carries only failure policy.
    allow_window_silence: bool,
    renderer: Arc<dyn AudioPcmRenderer>,
    cancellation: ExecutionCancellationToken,
}

enum RenderCompletion {
    NativeReprepare(native_reprepare::NativeReprepareCompletion),
    NativeAuthorHandoff(Box<native_author::NativeAuthorHandoffCompletion>),
    NativeAuthorTerminalBatch(author_batch::Completion),
    Pcm(PcmRenderCompletion),
    NativeEditor(Box<NativeEditorCompletion>),
    NativeParameterQuery(Box<NativeParameterQueryCompletion>),
    NativeObservations {
        generation: u64,
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        installation_generation: Option<std::num::NonZeroU64>,
        result: NativeObservationCompletion,
    },
    NativeOwnerBindings {
        generation: u64,
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        installation_generation: std::num::NonZeroU64,
        status: AudioPcmNativeOwnerBindingStatus,
    },
}

struct NativeEditorCompletion {
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    cancellation: ExecutionCancellationToken,
    claim: AudioOwnerInstallationClaim,
    intent: mondrian_core::NativeAudioEditorControlIntent,
    outcome: mondrian_core::NativeAudioEditorControlOutcome,
}

enum NativeObservationCompletion {
    SourceClosed(mondrian_core::Result<AudioPcmSourceCloseVerification>),
    Observed(Option<Box<mondrian_core::NativeAudioObservationBatch>>),
    PortNames {
        locator: mondrian_core::NativeAudioEditorLocator,
        observation: Option<Box<mondrian_core::NativeAudioPortNamesObservation>>,
    },
    Refused(AudioNativeObservationPollRefusal),
}

struct PcmRenderCompletion {
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    request: AudioPcmRenderRequest,
    allow_window_silence: bool,
    result: RenderCompletionResult,
}

enum RenderCompletionResult {
    Rendered(AudioBuffer),
    DeferredForNativeAuthor {
        target: Box<mondrian_core::NativeAudioEditorTarget>,
        entry_pending: bool,
    },
    DeferredForReprepare(mondrian_core::NativeAudioReprepareNotice),
    DeferredForEditorCleanup(mondrian_core::NativeAudioEditorTarget),
    Failed(String),
}

#[derive(Clone)]
struct PreparedAudioPcmRenderer {
    materialization_id: mondrian_core::AudioPcmRendererMaterializationId,
    owner: Arc<dyn AudioPcmRenderer>,
    continuity_model: AudioPcmContinuityModel,
    loop_range: Option<mondrian_core::AudioSampleLoop>,
    native_owner_binding_supported: bool,
    native_observations_supported: bool,
}

impl PreparedAudioPcmRenderer {
    fn validate_fresh_entry(&self, output: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        self.continuity_model.validate_fresh_entry(AudioSamplePosition::new(
            self.project_sample(output.sample()),
            output.rate(),
        ))
    }

    fn project_sample(&self, output_start: i64) -> i64 {
        self.loop_range.map_or(output_start, |range| range.project_sample(output_start))
    }
}

enum RenderQueuePushError {
    Closed(RenderWork),
    Busy(RenderWork),
}

struct RenderQueueState {
    pending: VecDeque<RenderWork>,
    author_batch: author_batch::Lane,
    stopped: bool,
    pcm_completion_wake: Weak<PcmCompletionWake>,
}

struct PcmCompletionWake(Weak<WorkRevisionSignal>);

/// Keeps a payload-free PCM wake subscription active. The consumer still
/// polls Playback to receive and validate the actual results.
#[must_use]
pub struct AudioPcmCompletionSubscription {
    _wake: Arc<PcmCompletionWake>,
}

struct RenderWorkQueue {
    state: Mutex<RenderQueueState>,
    #[cfg(test)]
    completion_publications: std::sync::atomic::AtomicUsize,
    scheduling: Mutex<AudioPlaybackProducerScheduling>,
    wake: Condvar,
    pcm_capacity: usize,
    retirement_queue: Arc<RenderOwnerRetirementQueue>,
    retirement_tracker: Arc<ForeignOwnerRetirementTracker>,
}

impl RenderWorkQueue {
    fn new(
        pcm_capacity: usize,
        retirement_queue: Arc<RenderOwnerRetirementQueue>,
        retirement_tracker: Arc<ForeignOwnerRetirementTracker>,
    ) -> Self {
        Self {
            state: Mutex::new(RenderQueueState {
                pending: VecDeque::with_capacity(pcm_capacity + MAX_PENDING_NATIVE_WORK),
                stopped: false,
                author_batch: author_batch::Lane::Vacant,
                pcm_completion_wake: Weak::new(),
            }),
            #[cfg(test)]
            completion_publications: std::sync::atomic::AtomicUsize::new(0),
            wake: Condvar::new(),
            scheduling: Mutex::new(AudioPlaybackProducerScheduling::Unregistered),
            pcm_capacity,
            retirement_queue,
            retirement_tracker,
        }
    }

    #[expect(
        clippy::result_large_err,
        reason = "Return rejected work and its original owners intact without a caller-side allocation."
    )]
    fn push(&self, work: RenderWork) -> Result<(), RenderWork> {
        self.try_push(work).map_err(|error| match error {
            RenderQueuePushError::Closed(work) | RenderQueuePushError::Busy(work) => work,
        })
    }

    #[expect(
        clippy::result_large_err,
        reason = "Busy/closed retain the inline work owner; boxing would add an unadmitted allocation."
    )]
    fn try_push(&self, work: RenderWork) -> Result<(), RenderQueuePushError> {
        let mut state = self.state.lock();
        if state.stopped {
            return Err(RenderQueuePushError::Closed(work));
        }
        // Every native variant shares the original five-entry control frontier.
        // Per-kind bounds below are additional limits, not separate reservations.
        if !matches!(&work, RenderWork::Pcm(_))
            && state
                .pending
                .iter()
                .filter(|queued| !matches!(queued, RenderWork::Pcm(_)))
                .count()
                + state.author_batch.outside_pending()
                >= MAX_PENDING_NATIVE_WORK
        {
            return Err(RenderQueuePushError::Busy(work));
        }
        if state.author_batch.busy()
            && matches!(
                &work,
                RenderWork::NativeAuthorHandoff(_) | RenderWork::NativeReprepare(_)
            )
        {
            return Err(RenderQueuePushError::Busy(work));
        }
        let limit = match &work {
            RenderWork::Pcm(_) => self.pcm_capacity,
            RenderWork::NativeEditor(_) => MAX_PENDING_NATIVE_EDITOR_WORK,
            RenderWork::NativeParameterQuery(_)
            | RenderWork::NativeObservations(_)
            | RenderWork::NativeReprepare(_)
            | RenderWork::NativeAuthorHandoff(_)
            | RenderWork::NativeOwnerBindings(_) => 1,
        };
        let kind = std::mem::discriminant(&work);
        if state
            .pending
            .iter()
            .filter(|queued| std::mem::discriminant(*queued) == kind)
            .count()
            >= limit
        {
            return Err(RenderQueuePushError::Busy(work));
        }
        debug_assert!(state.pending.len() < state.pending.capacity());
        if let RenderWork::NativeAuthorHandoff(work) = &work
            && let Some(batch) = &work.continuation
        {
            state.author_batch = author_batch::Lane::Queued(batch.identity.clone());
        }
        state.pending.push_back(work);
        self.wake.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<RenderWork> {
        let mut state = self.state.lock();
        loop {
            if let Some(work) = state.pending.pop_front() {
                if let RenderWork::NativeAuthorHandoff(work) = &work
                    && let Some(batch) = &work.continuation
                {
                    state.author_batch = author_batch::Lane::Active(batch.identity.clone());
                }
                return Some(work);
            }
            if state.stopped {
                return None;
            }
            self.wake.wait(&mut state);
        }
    }

    fn pop_pcm_during_editor_open(
        &self,
        renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
        until: std::time::Instant,
    ) -> Option<RenderWork> {
        let mut state = self.state.lock();
        loop {
            let now = std::time::Instant::now();
            if now >= until {
                return None;
            }
            if state.stopped {
                self.wake.wait_for(&mut state, until - now);
                continue;
            }
            let first_pcm = state.pending.iter().enumerate().find_map(|(index, work)| {
                if let RenderWork::Pcm(work) = work {
                    Some((index, work))
                } else {
                    None
                }
            });
            if let Some((index, work)) = first_pcm
                && work.renderer_id == renderer_id
                && matches!(work.request.continuity, AudioPcmContinuity::Continue(_))
            {
                return state.pending.remove(index);
            }
            // The first non-continuation PCM and all joined-owner controls
            // keep their FIFO place until this exact open settles.
            self.wake.wait_for(&mut state, until - now);
        }
    }

    fn take_pending(&self) -> VecDeque<RenderWork> {
        let mut state = self.state.lock();
        let mut pending = std::mem::replace(
            &mut state.pending,
            VecDeque::with_capacity(self.pcm_capacity + MAX_PENDING_NATIVE_WORK),
        );
        author_batch::drain_parked(&mut state, &mut pending);
        author_batch::retiring_queued(&mut state, &pending);
        pending
    }

    fn take_pending_preserving_native_controls(
        &self,
        renderer_id: Option<mondrian_core::AudioPcmRendererMaterializationId>,
        installed_generation: Option<std::num::NonZeroU64>,
        source: &Arc<mondrian_core::AudioOwnerInstallationSource>,
        policy: PcmRetirementPolicy,
    ) -> VecDeque<RenderWork> {
        let mut state = self.state.lock();
        let count = state.pending.len();
        // A bounded cold-control retirement owner, not a PCM sample allocation.
        // Rotate each original entry once so kept controls retain FIFO order.
        let mut retired = VecDeque::with_capacity(count + usize::from(state.author_batch.parked()));
        for _ in 0..count {
            let Some(work) = state.pending.pop_front() else {
                break;
            };
            // A same-renderer reanchor cancels old editor work. Keep it on
            // the serial queue so it can publish its refusal without SDK work.
            let editor = matches!(&work, RenderWork::NativeEditor(work)
                if Some(work.renderer_id) == renderer_id
                    && (work.cancellation.is_canceled()
                        || Some(work.claim.generation()) == installed_generation));
            // Suspension retires PCM, not the current installation's controls.
            // Existing native holds retain their original editor-only filter.
            let suspended_control = matches!(policy, PcmRetirementPolicy::Suspend)
                && match &work {
                    RenderWork::NativeOwnerBindings(work) => {
                        Some(work.renderer_id) == renderer_id
                            && Some(work.claim.generation()) == installed_generation
                    }
                    RenderWork::NativeAuthorHandoff(work) => {
                        work.continuation.is_none()
                            && Some(work.renderer_id) == renderer_id
                            && Some(work.expected.generation()) == installed_generation
                    }
                    _ => false,
                };
            let restart = matches!(&work, RenderWork::NativeReprepare(work)
                if work.preserve_for_slot(renderer_id, installed_generation));
            let batch = author_batch::preserve_work(&work, renderer_id, source, policy);
            if editor || suspended_control || restart || batch {
                state.pending.push_back(work);
            } else {
                retired.push_back(work);
            }
        }
        author_batch::drain_unpreserved(&mut state, &mut retired, renderer_id, source, policy);
        author_batch::retiring_queued(&mut state, &retired);
        retired
    }

    fn stop(&self) -> VecDeque<RenderWork> {
        let mut state = self.state.lock();
        state.stopped = true;
        let mut pending = std::mem::take(&mut state.pending);
        author_batch::drain_parked(&mut state, &mut pending);
        author_batch::retiring_queued(&mut state, &pending);
        self.wake.notify_all();
        pending
    }
}

/// Owned platform boundary for one realtime PCM output lifecycle.
///
/// Audio Playback is the sole render-generation and queue admission authority.
/// The adapter owns its concrete stream, bounded queue and callback revisions.
/// A deactivation token identifies a software callback obligation: it does not
/// prove that samples already submitted to a DAC have physically drained.
pub trait AudioOutputAdapter: Send {
    /// Optional shared cancellation flag set before owned output shutdown.
    fn shutdown_signal(&self) -> Option<Arc<AtomicBool>> {
        None
    }

    /// Poll at most one concrete lifecycle transition without blocking.
    fn poll(&mut self) -> Option<RealtimeAudioOutputEvent>;
    /// Admit one complete PCM buffer atomically, or reject without partial admission.
    fn enqueue(&mut self, buffer: &AudioBuffer) -> Result<(), RealtimeAudioOutputEnqueueError>;
    /// Discard queued PCM safely with respect to concurrent callback queue access.
    /// This does not acknowledge callbacks that already own an active output block.
    fn clear(&mut self);
    /// Check that deactivation can issue a fresh revision before changing state.
    fn validate_deactivation(&self) -> Result<(), RealtimeAudioOutputControlError>;
    /// Prevent new active callback entry and return its exact outstanding obligation.
    /// Already running callbacks may finish; absent output returns `None`.
    fn deactivate(
        &self,
    ) -> Result<Option<RealtimeAudioOutputQuiescenceToken>, RealtimeAudioOutputControlError>;
    /// Verify this exact stream/revision has no active callbacks still using old PCM.
    /// Reject foreign or superseded tokens; do not infer acknowledgement from inactivity.
    fn is_quiescent(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
    ) -> Result<bool, RealtimeAudioOutputControlError>;
    /// After exact acknowledgement, prepare the prefix for the next callback.
    /// A stale callback boundary returns the remaining queue position without
    /// activating. Errors leave the queued prefix and activation unchanged.
    fn activate_after_discard(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
        activation: RealtimeAudioOutputActivation,
    ) -> Result<RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputControlError>;
    /// Complete queued PCM frames, excluding frames already submitted to the device.
    fn buffered_frames(&self) -> usize;
    /// Fixed logical queue capacity in complete frames, when output exists.
    fn capacity_frames(&self) -> Option<usize>;
    /// Coherent current stream/callback evidence, with an explicit capture time.
    fn snapshot(&self) -> Option<RealtimeAudioOutputSnapshot>;

    /// Close every owned output worker and return actual software lifetime evidence.
    /// The default is valid only for adapters that own no worker.
    fn shutdown_and_wait(&mut self) -> RealtimeAudioOutputShutdownEvidence {
        RealtimeAudioOutputShutdownEvidence::no_worker_owner()
    }

    /// Request device intent; return whether this adapter accepts that intent.
    fn set_device_selection(&self, _selection: RealtimeAudioOutputDeviceSelection) -> bool {
        false
    }

    /// Current explicit device intent, independently of transient open failures.
    fn device_selection(&self) -> RealtimeAudioOutputDeviceSelection {
        RealtimeAudioOutputDeviceSelection::SystemDefault
    }
    /// Request validation-only retirement of the exact current stream generation.
    #[cfg(feature = "validation")]
    fn request_controlled_recycle(
        &self,
        _expected_stream_generation: u64,
    ) -> Result<(), AudioPlaybackValidationError> {
        Err(AudioPlaybackValidationError::UnsupportedAdapter)
    }
}

struct OwnedAudioOutput {
    owner: Option<Box<dyn AudioOutputAdapter>>,
}

impl OwnedAudioOutput {
    fn new(owner: Box<dyn AudioOutputAdapter>) -> Self {
        Self { owner: Some(owner) }
    }

    fn take(&mut self) -> Option<Box<dyn AudioOutputAdapter>> {
        self.owner.take()
    }
}

impl Deref for OwnedAudioOutput {
    type Target = dyn AudioOutputAdapter;

    fn deref(&self) -> &Self::Target {
        self.owner
            .as_deref()
            .expect("Audio output owner must be present while playback is live")
    }
}

impl DerefMut for OwnedAudioOutput {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.owner
            .as_deref_mut()
            .expect("Audio output owner must be present while playback is live")
    }
}

type OrdinaryAudioOwnerDropTask = Box<dyn FnOnce() + Send + 'static>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct OrdinaryAudioOwnerHandoffEvidence {
    start_failures: u32,
    spawner_panics: u32,
    owner_abandonments: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ForeignOwnerRetirementEvidence {
    panics: u32,
    owner_abandonments: u32,
}

#[derive(Default)]
struct RetiredRenderOwners {
    pending: VecDeque<RenderWork>,
    renderers: VecDeque<Arc<dyn AudioPcmRenderer>>,
    errors: VecDeque<mondrian_core::MondrianError>,
    native_author_requests: VecDeque<Box<dyn AudioPcmNativeAuthorHandoff>>,
}

impl RetiredRenderOwners {
    fn is_empty(&self) -> bool {
        self.pending.is_empty()
            && self.renderers.is_empty()
            && self.errors.is_empty()
            && self.native_author_requests.is_empty()
    }

    fn owner_units(&self) -> usize {
        self.pending
            .len()
            .saturating_add(self.renderers.len())
            .saturating_add(self.errors.len())
            .saturating_add(self.native_author_requests.len())
    }

    fn append(&mut self, mut other: Self) {
        self.pending.append(&mut other.pending);
        self.renderers.append(&mut other.renderers);
        self.errors.append(&mut other.errors);
        self.native_author_requests.append(&mut other.native_author_requests);
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum RenderOwnerRetirementLane {
    General,
    // Only the exact receipt of a successful restart installation can enter here.
    // A previously evicted renderer can wait for a foreign process on General.
    InstalledNativeReprepare,
}

impl RenderOwnerRetirementLane {
    const ALL: [Self; 2] = [Self::General, Self::InstalledNativeReprepare];

    fn thread_name(self) -> &'static str {
        match self {
            Self::General => "mondrian-audio-render-retirement",
            Self::InstalledNativeReprepare => "mondrian-audio-reprepare-retirement",
        }
    }
}

struct RenderOwnerRetirementQueueState {
    pending: [RetiredRenderOwners; RenderOwnerRetirementLane::ALL.len()],
    stopped: bool,
}

struct RenderOwnerRetirementQueue {
    state: Mutex<RenderOwnerRetirementQueueState>,
    wake: [Condvar; RenderOwnerRetirementLane::ALL.len()],
    faulted: Arc<AtomicBool>,
}

impl RenderOwnerRetirementQueue {
    fn new(faulted: Arc<AtomicBool>) -> Self {
        Self {
            state: Mutex::new(RenderOwnerRetirementQueueState {
                pending: Default::default(),
                stopped: false,
            }),
            wake: Default::default(),
            faulted,
        }
    }

    #[expect(
        clippy::result_large_err,
        reason = "Return rejected owners intact without allocating or dropping them on the caller."
    )]
    fn push(
        &self,
        lane: RenderOwnerRetirementLane,
        retired: RetiredRenderOwners,
    ) -> Result<(), RetiredRenderOwners> {
        if retired.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock();
        let pending_units: usize = state.pending.iter().map(RetiredRenderOwners::owner_units).sum();
        if state.stopped
            || pending_units.saturating_add(retired.owner_units()) > MAX_RETIRED_RENDER_OWNERS
        {
            self.faulted.store(true, AtomicOrdering::Release);
            return Err(retired);
        }
        let pending = &mut state.pending[lane as usize];
        if pending.is_empty() {
            *pending = retired;
        } else {
            pending.append(retired);
        }
        self.wake[lane as usize].notify_one();
        Ok(())
    }

    fn pop(&self, lane: RenderOwnerRetirementLane) -> Option<RetiredRenderOwners> {
        let mut state = self.state.lock();
        loop {
            let pending = &mut state.pending[lane as usize];
            if !pending.is_empty() {
                return Some(std::mem::take(pending));
            }
            if state.stopped {
                return None;
            }
            self.wake[lane as usize].wait(&mut state);
        }
    }

    fn stop(&self) {
        let mut state = self.state.lock();
        state.stopped = true;
        for wake in &self.wake {
            wake.notify_all();
        }
    }

    fn take_pending(&self) -> [RetiredRenderOwners; RenderOwnerRetirementLane::ALL.len()] {
        std::mem::take(&mut self.state.lock().pending)
    }

    fn mark_faulted(&self) {
        self.faulted.store(true, AtomicOrdering::Release);
    }
}

fn retire_render_owners(
    mut retired: RetiredRenderOwners,
    queue: &RenderOwnerRetirementQueue,
    tracker: &ForeignOwnerRetirementTracker,
) -> ForeignOwnerRetirementEvidence {
    let mut evidence = ForeignOwnerRetirementEvidence::default();
    while let Some(work) = retired.pending.pop_front() {
        let ticket = author_batch::retirement_ticket(&work);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match work {
            RenderWork::NativeReprepare(work) => {
                native_reprepare::retire_work(work, queue, tracker)
            }
            work => drop(work),
        }));
        author_batch::finish_retirement(ticket, result.is_ok());
        if let Err(payload) = result {
            evidence.panics = evidence.panics.saturating_add(1);
            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                evidence.owner_abandonments = evidence.owner_abandonments.saturating_add(1);
            }
        }
    }
    while let Some(request) = retired.native_author_requests.pop_front() {
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request)))
        {
            evidence.panics = evidence.panics.saturating_add(1);
            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                evidence.owner_abandonments = evidence.owner_abandonments.saturating_add(1);
            }
        }
    }
    while let Some(renderer) = retired.renderers.pop_front() {
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(renderer)))
        {
            evidence.panics = evidence.panics.saturating_add(1);
            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                evidence.owner_abandonments = evidence.owner_abandonments.saturating_add(1);
            }
        }
    }
    while let Some(error) = retired.errors.pop_front() {
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(error)))
        {
            evidence.panics = evidence.panics.saturating_add(1);
            evidence.owner_abandonments = evidence.owner_abandonments.saturating_add(1);
            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                evidence.owner_abandonments = evidence.owner_abandonments.saturating_add(1);
            }
        }
    }
    evidence
}

fn enqueue_retired_render_owners(
    queue: &RenderOwnerRetirementQueue,
    tracker: &ForeignOwnerRetirementTracker,
    retired: RetiredRenderOwners,
) {
    enqueue_retired_render_owners_on(queue, tracker, retired, RenderOwnerRetirementLane::General);
}

fn enqueue_retired_render_owners_on(
    queue: &RenderOwnerRetirementQueue,
    tracker: &ForeignOwnerRetirementTracker,
    retired: RetiredRenderOwners,
    lane: RenderOwnerRetirementLane,
) {
    if let Err(retired) = queue.push(lane, retired) {
        let owner_units = retired.owner_units().min(u32::MAX as usize) as u32;
        std::mem::forget(retired);
        tracker
            .record(ForeignOwnerRetirementEvidence { panics: 0, owner_abandonments: owner_units });
    }
}

fn run_render_owner_retirement_worker(
    queue: &RenderOwnerRetirementQueue,
    tracker: &ForeignOwnerRetirementTracker,
    lane: RenderOwnerRetirementLane,
) {
    while let Some(retired) = queue.pop(lane) {
        let evidence = retire_render_owners(retired, queue, tracker);
        if evidence.panics > 0 || evidence.owner_abandonments > 0 {
            queue.mark_faulted();
        }
        tracker.record(evidence);
    }
}

struct RenderOwnerRetirementWorker {
    handle: JoinHandle<()>,
    terminal: Arc<AtomicU8>,
}

fn handoff_audio_output_owner(owner: Box<dyn AudioOutputAdapter>) {
    handoff_ordinary_audio_owner(owner);
}

fn handoff_ordinary_audio_owner<T>(owner: T)
where
    T: Send + 'static,
{
    let evidence = handoff_ordinary_audio_owner_with_spawner(owner, |work| {
        thread::Builder::new().name("mondrian-audio-owner-drop".to_owned()).spawn(work)
    });
    if evidence.start_failures > 0 || evidence.spawner_panics > 0 {
        tracing::error!(
            start_failures = evidence.start_failures,
            spawner_panics = evidence.spawner_panics,
            owner_abandonments = evidence.owner_abandonments,
            "Audio Playback ordinary-drop owner handoff failed closed"
        );
    }
}

/// Move a renderer that could not enter a qualified `AudioPlayback` owner off
/// the caller thread.
///
/// This is only for construction/unavailable fallbacks where no Playback
/// receipt can exist. Live Playback rejection paths use its tracked retirement
/// worker instead.
pub fn handoff_unqualified_audio_pcm_renderer(renderer: Arc<dyn AudioPcmRenderer>) {
    handoff_ordinary_audio_owner(renderer);
}

fn handoff_ordinary_audio_owner_with_spawner<T, F>(
    owner: T,
    spawn: F,
) -> OrdinaryAudioOwnerHandoffEvidence
where
    T: Send + 'static,
    F: FnOnce(OrdinaryAudioOwnerDropTask) -> io::Result<JoinHandle<()>>,
{
    let retained_owner = Arc::new(Mutex::new(Some(owner)));
    let worker_owner = Arc::clone(&retained_owner);
    let work: OrdinaryAudioOwnerDropTask = Box::new(move || {
        let Some(owner) = worker_owner.lock().take() else {
            return;
        };
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))
        {
            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                tracing::error!(
                    "Audio Playback ordinary-drop owner panicked with an opaque payload"
                );
            } else {
                tracing::error!("Audio Playback ordinary-drop owner panicked");
            }
        }
    });
    let spawn_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| spawn(work)));
    match spawn_result {
        Ok(Ok(worker)) => {
            drop(worker);
            OrdinaryAudioOwnerHandoffEvidence::default()
        }
        Ok(Err(error)) => {
            let (_kind, error_owner_abandoned) = abandon_io_error(error);
            let owner_abandonments = abandon_retained_owner(&retained_owner);
            OrdinaryAudioOwnerHandoffEvidence {
                start_failures: 1,
                owner_abandonments: owner_abandonments
                    .saturating_add(u32::from(error_owner_abandoned)),
                ..OrdinaryAudioOwnerHandoffEvidence::default()
            }
        }
        Err(payload) => {
            let payload_abandoned =
                u32::from(dispose_canonical_or_abandon_opaque_panic_payload(payload));
            OrdinaryAudioOwnerHandoffEvidence {
                start_failures: 1,
                spawner_panics: 1,
                owner_abandonments: abandon_retained_owner(&retained_owner)
                    .saturating_add(payload_abandoned),
            }
        }
    }
}

fn abandon_retained_owner<T>(owner: &Arc<Mutex<Option<T>>>) -> u32 {
    let Some(owner) = owner.lock().take() else {
        return 0;
    };
    std::mem::forget(owner);
    1
}

fn abandon_retained_audio_playback_owner(owner: &Arc<Mutex<Option<AudioPlayback>>>) -> u32 {
    let mut retained = owner.lock();
    let Some(mut owner) = retained.take() else {
        return 0;
    };
    owner.begin_shutdown();
    owner.render_retirement_queue.stop();
    std::mem::forget(owner);
    1
}

impl AudioOutputAdapter for RealtimeAudioOutputManager {
    fn shutdown_signal(&self) -> Option<Arc<AtomicBool>> {
        Some(RealtimeAudioOutputManager::shutdown_signal(self))
    }

    fn poll(&mut self) -> Option<RealtimeAudioOutputEvent> {
        RealtimeAudioOutputManager::poll(self)
    }

    fn enqueue(&mut self, buffer: &AudioBuffer) -> Result<(), RealtimeAudioOutputEnqueueError> {
        RealtimeAudioOutputManager::enqueue(self, buffer)
    }

    fn clear(&mut self) {
        RealtimeAudioOutputManager::clear(self);
    }

    fn validate_deactivation(&self) -> Result<(), RealtimeAudioOutputControlError> {
        RealtimeAudioOutputManager::validate_deactivation(self)
    }

    fn deactivate(
        &self,
    ) -> Result<Option<RealtimeAudioOutputQuiescenceToken>, RealtimeAudioOutputControlError> {
        RealtimeAudioOutputManager::deactivate(self)
    }

    fn is_quiescent(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
    ) -> Result<bool, RealtimeAudioOutputControlError> {
        RealtimeAudioOutputManager::is_quiescent(self, token)
    }

    fn activate_after_discard(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
        activation: RealtimeAudioOutputActivation,
    ) -> Result<RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputControlError> {
        RealtimeAudioOutputManager::activate_after_discard(self, token, activation)
    }

    fn buffered_frames(&self) -> usize {
        RealtimeAudioOutputManager::buffered_frames(self)
    }

    fn capacity_frames(&self) -> Option<usize> {
        RealtimeAudioOutputManager::capacity_frames(self)
    }

    fn snapshot(&self) -> Option<RealtimeAudioOutputSnapshot> {
        RealtimeAudioOutputManager::snapshot(self)
    }

    fn shutdown_and_wait(&mut self) -> RealtimeAudioOutputShutdownEvidence {
        RealtimeAudioOutputManager::shutdown_and_wait(self)
    }

    fn set_device_selection(&self, selection: RealtimeAudioOutputDeviceSelection) -> bool {
        RealtimeAudioOutputManager::set_device_selection(self, selection)
    }

    fn device_selection(&self) -> RealtimeAudioOutputDeviceSelection {
        RealtimeAudioOutputManager::device_selection(self)
    }

    #[cfg(feature = "validation")]
    fn request_controlled_recycle(
        &self,
        expected_stream_generation: u64,
    ) -> Result<(), AudioPlaybackValidationError> {
        RealtimeAudioOutputManager::request_controlled_recycle(self, expected_stream_generation)
            .map_err(|error| match error {
                RealtimeAudioOutputRecycleError::OutputUnavailable => {
                    AudioPlaybackValidationError::OutputUnavailable
                }
                RealtimeAudioOutputRecycleError::StreamGenerationMismatch { expected, actual } => {
                    AudioPlaybackValidationError::StreamGenerationMismatch { expected, actual }
                }
                RealtimeAudioOutputRecycleError::WorkerUnavailable => {
                    AudioPlaybackValidationError::WorkerUnavailable
                }
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeControlHold {
    AuthorStateEntry {
        target: mondrian_core::NativeAudioEditorTarget,
        phase: AuthorStateEntryPhase,
    },
    AuthorPending {
        target: mondrian_core::NativeAudioEditorTarget,
        first_unrendered_sample: Option<i64>,
    },
    Reprepare {
        notice: mondrian_core::NativeAudioReprepareNotice,
        phase: NativeRepreparePhase,
        admission: NativeReprepareAdmission,
    },
    EditorCleanupPending(mondrian_core::NativeAudioEditorTarget),
    EditorDetachedAwaitingQuiescence(mondrian_core::NativeAudioEditorTarget),
    EditorCleanupCompletePaused(mondrian_core::NativeAudioEditorTarget),
}

// Retained callback/PCM retirement facts, never native or installation authority.
// A future service must still revalidate the actual slot, claim and Runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NativeReprepareOutputRetired {
    generation: u64,
    renderer_id: mondrian_core::AudioPcmRendererMaterializationId,
    installed_generation: Option<std::num::NonZeroU64>,
    token: Option<RealtimeAudioOutputQuiescenceToken>,
    stream_generation: Option<u64>,
    anchor: AudioSamplePosition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeRepreparePhase {
    WaitingOutput,
    OutputRetired(NativeReprepareOutputRetired),
}

impl NativeControlHold {
    fn cleanup_target(self) -> Option<mondrian_core::NativeAudioEditorTarget> {
        match self {
            Self::Reprepare { .. } | Self::AuthorPending { .. } | Self::AuthorStateEntry { .. } => {
                None
            }
            Self::EditorCleanupPending(target)
            | Self::EditorDetachedAwaitingQuiescence(target)
            | Self::EditorCleanupCompletePaused(target) => Some(target),
        }
    }
}

#[derive(Clone, Copy)]
struct NativeControlOutputRetirement {
    generation: u64,
    token: Option<RealtimeAudioOutputQuiescenceToken>,
    stream_generation: Option<u64>,
    media_anchor: Option<AudioSamplePosition>,
    acknowledged: bool,
}

/// Deep Module owning realtime output, render worker, generations, watermarks, and preroll.
pub struct AudioPlayback {
    pcm_journal: crate::pcm_journal::PcmJournal,
    config: AudioPlaybackConfig,
    output: OwnedAudioOutput,
    output_shutdown_signal: Option<Arc<AtomicBool>>,
    render_queue: Arc<RenderWorkQueue>,
    render_retirement_queue: Arc<RenderOwnerRetirementQueue>,
    render_retirement_faulted: Arc<AtomicBool>,
    foreign_owner_retirements: Arc<ForeignOwnerRetirementTracker>,
    render_worker: Option<JoinHandle<()>>,
    render_worker_terminal: Arc<AtomicU8>,
    render_retirement_workers: Vec<RenderOwnerRetirementWorker>,
    completion_rx: mpsc::Receiver<RenderCompletion>,
    shutdown_pending_render_work: VecDeque<RenderWork>,
    render_execution_unavailable: bool,
    shutdown_requested: bool,
    renderer: Option<PreparedAudioPcmRenderer>,
    // Only this actual Media slot owner creates claims. Runtime consumers get
    // read-only registrations; candidates will use this same serial worker.
    owner_installation: Arc<AudioOwnerInstallationSource>,
    native_owner_binding_status: Option<AudioPcmNativeOwnerBindingStatus>,
    // Observed metadata admits exact same-object Close after author rebindings.
    // Runtime still validates the actual native attachment on the serial worker.
    native_editor_attachment: Option<(
        mondrian_core::AudioPcmRendererMaterializationId,
        mondrian_core::NativeAudioEditorTarget,
    )>,
    native_parameter_query_pending: Option<NativeParameterQueryPending>,
    source_close_admission: Option<source_close::SourceCloseAdmission>,
    native_diagnostic_in_flight: Option<(u64, mondrian_core::AudioPcmRendererMaterializationId)>,
    native_author_handoff_in_flight:
        Option<(u64, mondrian_core::AudioPcmRendererMaterializationId)>,
    native_observation_schedule: NativeObservationSchedule,
    native_author_state_entry_request: Option<Box<native_author::NativeAuthorHandoffWork>>,
    native_diagnostic_discarded_records: u64,
    generation: u64,
    generation_cancellation: ExecutionCancellationToken,
    // PCM scheduling can rotate while this same registered native owner is
    // retained. Actual slot/claim replacement and shutdown cancel its controls.
    native_control_cancellation: ExecutionCancellationToken,
    generation_entry_pending: bool,
    in_flight: usize,
    in_flight_frames: usize,
    next_start_sample: i64,
    generation_render_anchor: Option<AudioSamplePosition>,
    // Logical offset of the queue head from the generation origin.
    // A callback may advance while the control thread removes a staged prefix.
    output_discarded_frames: usize,
    media_anchor: Option<AudioSamplePosition>,
    stream_media_anchor: Option<(u64, AudioSamplePosition)>,
    quiescence_token: Option<RealtimeAudioOutputQuiescenceToken>,
    output_generation_ready: bool,
    activation_preroll_satisfied: bool,
    render_substitution_count: u64,
    render_generation_recovery_count: u64,
    consecutive_render_generation_failures: u32,
    render_blocked: bool,
    native_control_hold: Option<NativeControlHold>,
    native_control_output_retirement: Option<NativeControlOutputRetirement>,
    stale_completion_count: u64,
    canceled_render_count: u64,
    /// Interval start in physical stream frames. Round only after subtraction.
    underrun_baseline_frames: u64,
    last_underrun_frames: u64,
    underrun_recovery_count: u64,
    recovery_preroll: bool,
    output_lifecycle: AudioOutputLifecycleDiagnostics,
    latest_output_device_evidence: Option<RealtimeAudioOutputDeviceEvidence>,
    render_workers_started: u32,
    render_workers_terminated: u32,
    render_worker_panics: u32,
    render_worker_owner_abandonments: u32,
    render_worker_terminal_evidence_missing: u32,
    render_current_thread_detachments: u32,
    render_retirement_workers_started: u32,
    render_retirement_workers_terminated: u32,
    render_retirement_worker_panics: u32,
    render_retirement_worker_owner_abandonments: u32,
    render_retirement_worker_terminal_evidence_missing: u32,
    render_retirement_current_thread_detachments: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AudioPlaybackPollPreflight {
    authority: AudioSamplePosition,
    activation_authority: Option<AudioSamplePosition>,
    activation_callback_count: Option<u64>,
    elapsed_skip_frames: Option<usize>,
    admission_target_frames: usize,
    external_output_retirement_pending: bool,
}

#[derive(Clone, Copy)]
enum PcmRetirementPolicy {
    FreshContinuity,
    /// Retire PCM without admitting Enter or replacing the installed owner.
    Suspend,
    BeginNativeHold,
    PreserveNativeHold,
}

enum CompletionAdmission {
    Accepted,
    SubstitutedWithSilence(String),
    InvalidateGeneration(String),
    DeferForReprepare(mondrian_core::NativeAudioReprepareNotice),
    DeferForEditorCleanup(mondrian_core::NativeAudioEditorTarget),
    DeferForNativeAuthor {
        target: mondrian_core::NativeAudioEditorTarget,
        entry_pending: bool,
    },
}

impl AudioPlayback {
    /// Semantic layout shared by the prepared source and device for this owner.
    pub const fn output_layout(&self) -> AudioChannelLayout {
        self.config.channel_layout
    }

    /// Maximum PCM frames requested by this owner's validated scheduler policy.
    pub const fn render_chunk_frames(&self) -> usize {
        self.config.chunk_frames
    }

    /// Replace the single PCM wake subscription for this Playback. Dropping
    /// the subscription can race with one notification already in progress.
    pub fn subscribe_pcm_completions(
        &self,
        signal: &Arc<WorkRevisionSignal>,
    ) -> AudioPcmCompletionSubscription {
        let wake = Arc::new(PcmCompletionWake(Arc::downgrade(signal)));
        self.render_queue.state.lock().pcm_completion_wake = Arc::downgrade(&wake);
        AudioPcmCompletionSubscription { _wake: wake }
    }

    /// Read actual producer entry/exit facts without implying deadline qualification.
    /// This ordinary control read is outside the device and DSP callback paths.
    pub fn producer_scheduling(&self) -> AudioPlaybackProducerScheduling {
        *self.render_queue.scheduling.lock()
    }

    /// Construct Audio Playback with the validated product policy.
    pub fn product_default() -> Result<Self, AudioPlaybackCreateError> {
        let config = AudioPlaybackConfig::product_default();
        validate_config(config)?;
        Self::with_output(
            config,
            Box::new(RealtimeAudioOutputManager::new(
                config.sample_rate,
                config.channel_layout,
            )),
        )
    }

    /// Construct production Audio Playback with a dedicated CPAL lifecycle thread and render worker.
    pub fn new(config: AudioPlaybackConfig) -> Result<Self, AudioPlaybackCreateError> {
        validate_config(config)?;
        let output = RealtimeAudioOutputManager::new(config.sample_rate, config.channel_layout);
        Self::with_output(config, Box::new(output))
    }

    /// Construct production Audio Playback with one explicit runtime device intent.
    pub fn new_with_output_device(
        config: AudioPlaybackConfig,
        selection: RealtimeAudioOutputDeviceSelection,
    ) -> Result<Self, AudioPlaybackCreateError> {
        validate_config(config)?;
        let output = RealtimeAudioOutputManager::new_with_device_selection(
            config.sample_rate,
            config.channel_layout,
            selection,
        );
        Self::with_output(config, Box::new(output))
    }

    /// Construct the canonical serial render owner with an owned platform output adapter.
    ///
    /// The adapter must implement the exact queue and callback token contract in
    /// [`AudioOutputAdapter`]. This is the same constructor used by the native
    /// device constructors; renderer admission and lifetime ownership remain here.
    pub fn with_output(
        config: AudioPlaybackConfig,
        output: Box<dyn AudioOutputAdapter>,
    ) -> Result<Self, AudioPlaybackCreateError> {
        Self::with_output_and_spawner(config, output, spawn_render_worker)
    }

    fn with_output_and_spawner(
        config: AudioPlaybackConfig,
        output: Box<dyn AudioOutputAdapter>,
        spawner: impl FnOnce(
            Arc<RenderWorkQueue>,
            mpsc::Sender<RenderCompletion>,
            Arc<AtomicU8>,
        ) -> io::Result<JoinHandle<()>>,
    ) -> Result<Self, AudioPlaybackCreateError> {
        if let Err(error) = validate_config(config) {
            handoff_audio_output_owner(output);
            return Err(error.into());
        }
        let pcm_journal = match crate::pcm_journal::PcmJournal::for_playback_config(config) {
            Ok(journal) => journal,
            Err(error) => {
                handoff_audio_output_owner(output);
                return Err(error.into());
            }
        };
        let output_shutdown_signal = output.shutdown_signal();
        let foreign_owner_retirements = Arc::new(ForeignOwnerRetirementTracker::default());
        let render_retirement_faulted = Arc::new(AtomicBool::new(false));
        let render_retirement_queue = Arc::new(RenderOwnerRetirementQueue::new(Arc::clone(
            &render_retirement_faulted,
        )));
        let mut render_retirement_workers =
            Vec::with_capacity(RenderOwnerRetirementLane::ALL.len());
        for lane in RenderOwnerRetirementLane::ALL {
            let terminal = Arc::new(AtomicU8::new(RENDER_WORKER_TERMINAL_UNKNOWN));
            let retirement_spawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                spawn_render_owner_retirement_worker(
                    Arc::clone(&render_retirement_queue),
                    Arc::clone(&foreign_owner_retirements),
                    Arc::clone(&terminal),
                    lane,
                )
            }));
            let error = match retirement_spawn {
                Ok(Ok(handle)) => {
                    render_retirement_workers
                        .push(RenderOwnerRetirementWorker { handle, terminal });
                    continue;
                }
                Ok(Err(error)) => {
                    let (kind, owner_abandoned) = abandon_io_error(error);
                    if owner_abandoned {
                        tracing::error!(
                            "Audio Playback retirement-worker spawn error owner was abandoned"
                        );
                    }
                    io::Error::from(kind)
                }
                Err(payload) => {
                    if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                        tracing::error!("Audio Playback retirement-worker spawner panicked with an opaque payload");
                    }
                    io::Error::other("Audio Playback render-owner retirement spawner panicked")
                }
            };
            stop_initial_retirement_workers(&render_retirement_queue, render_retirement_workers);
            handoff_audio_output_owner(output);
            return Err(AudioPlaybackCreateError::RenderRetirementWorkerSpawn(error));
        }
        let render_queue = Arc::new(RenderWorkQueue::new(
            config.max_in_flight,
            Arc::clone(&render_retirement_queue),
            Arc::clone(&foreign_owner_retirements),
        ));
        let worker_queue = Arc::clone(&render_queue);
        let (completion_tx, completion_rx) = mpsc::channel::<RenderCompletion>();
        let render_worker_terminal = Arc::new(AtomicU8::new(RENDER_WORKER_TERMINAL_UNKNOWN));
        let spawn_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            spawner(
                worker_queue,
                completion_tx,
                Arc::clone(&render_worker_terminal),
            )
        }));
        let render_worker = match spawn_result {
            Ok(Ok(worker)) => worker,
            Ok(Err(error)) => {
                // This adapter's closed Copy enum has no foreign destructor;
                // drop its io wrapper normally rather than leaking known state.
                let scheduling = error
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<AudioThreadSchedulingError>())
                    .copied();
                let (kind, error_owner_abandoned) = if scheduling.is_some() {
                    let kind = error.kind();
                    drop(error);
                    (kind, false)
                } else {
                    abandon_io_error(error)
                };
                if error_owner_abandoned {
                    tracing::error!("Audio Playback render-worker spawn error owner was abandoned");
                }
                stop_initial_retirement_workers(
                    &render_retirement_queue,
                    render_retirement_workers,
                );
                handoff_audio_output_owner(output);
                return Err(match scheduling {
                    Some(error) => AudioPlaybackCreateError::ProducerScheduling(error),
                    None => AudioPlaybackCreateError::RenderWorkerSpawn(io::Error::from(kind)),
                });
            }
            Err(payload) => {
                let opaque_payload_abandoned =
                    dispose_canonical_or_abandon_opaque_panic_payload(payload);
                stop_initial_retirement_workers(
                    &render_retirement_queue,
                    render_retirement_workers,
                );
                handoff_audio_output_owner(output);
                if opaque_payload_abandoned {
                    tracing::error!(
                        "Audio Playback render-worker spawner panicked with an opaque payload"
                    );
                }
                return Err(AudioPlaybackCreateError::RenderWorkerSpawn(
                    io::Error::other("Audio Playback render-worker spawner panicked"),
                ));
            }
        };
        Ok(Self {
            pcm_journal,
            config,
            output: OwnedAudioOutput::new(output),
            output_shutdown_signal,
            render_queue,
            render_retirement_queue,
            render_retirement_faulted,
            foreign_owner_retirements,
            render_worker: Some(render_worker),
            render_worker_terminal,
            render_retirement_workers_started: render_retirement_workers.len() as u32,
            render_retirement_workers,
            completion_rx,
            shutdown_pending_render_work: VecDeque::with_capacity(
                config.max_in_flight + MAX_PENDING_NATIVE_WORK,
            ),
            render_execution_unavailable: false,
            shutdown_requested: false,
            renderer: None,
            owner_installation: Arc::new(AudioOwnerInstallationSource::new()),
            native_owner_binding_status: None,
            native_editor_attachment: None,
            native_parameter_query_pending: None,
            source_close_admission: None,
            native_diagnostic_in_flight: None,
            native_author_handoff_in_flight: None,
            native_observation_schedule: NativeObservationSchedule::Ready,
            native_author_state_entry_request: None,
            native_diagnostic_discarded_records: 0,
            generation: 1,
            generation_cancellation: ExecutionCancellationToken::new(),
            native_control_cancellation: ExecutionCancellationToken::new(),
            generation_entry_pending: true,
            in_flight: 0,
            in_flight_frames: 0,
            next_start_sample: 0,
            generation_render_anchor: None,
            output_discarded_frames: 0,
            media_anchor: None,
            stream_media_anchor: None,
            quiescence_token: None,
            output_generation_ready: false,
            activation_preroll_satisfied: false,
            render_substitution_count: 0,
            render_generation_recovery_count: 0,
            consecutive_render_generation_failures: 0,
            render_blocked: false,
            native_control_hold: None,
            native_control_output_retirement: None,
            stale_completion_count: 0,
            canceled_render_count: 0,
            underrun_baseline_frames: 0,
            last_underrun_frames: 0,
            underrun_recovery_count: 0,
            recovery_preroll: false,
            output_lifecycle: AudioOutputLifecycleDiagnostics::default(),
            latest_output_device_evidence: None,
            render_workers_started: 1,
            render_workers_terminated: 0,
            render_worker_panics: 0,
            render_worker_owner_abandonments: 0,
            render_worker_terminal_evidence_missing: 0,
            render_current_thread_detachments: 0,
            render_retirement_workers_terminated: 0,
            render_retirement_worker_panics: 0,
            render_retirement_worker_owner_abandonments: 0,
            render_retirement_worker_terminal_evidence_missing: 0,
            render_retirement_current_thread_detachments: 0,
        })
    }

    /// Cancel, wake, and synchronously reclaim render and output workers.
    pub fn shutdown(self) -> Result<(), AudioPlaybackShutdownError> {
        let evidence = self.shutdown_and_wait();
        if evidence.render_worker_panics > 0 || evidence.render_retirement_worker_panics > 0 {
            Err(AudioPlaybackShutdownError::RenderWorkerPanicked)
        } else if evidence.output.worker_panics > 0 {
            Err(AudioPlaybackShutdownError::OutputWorkerPanicked)
        } else if evidence.render_current_thread_detachments > 0
            || evidence.render_retirement_current_thread_detachments > 0
            || evidence.output.current_thread_detachments > 0
        {
            Err(AudioPlaybackShutdownError::CurrentThreadDetachments)
        } else if !evidence.all_workers_terminated() {
            Err(AudioPlaybackShutdownError::IncompleteWorkerClosure)
        } else {
            Ok(())
        }
    }

    /// Stop PCM production and synchronously reclaim render and device workers.
    pub fn shutdown_and_wait(mut self) -> AudioPlaybackShutdownEvidence {
        self.begin_shutdown();
        self.stop_render_worker();
        self.retire_pending_render_completions();
        self.flush_shutdown_pending_render_work();
        if let Some(renderer) = self.renderer.take() {
            self.handoff_retired_render_owners(VecDeque::new(), Some(renderer.owner));
        }
        self.stop_render_retirement_worker();
        let native_children_complete = self.foreign_owner_retirements.seal();
        let retirement = self.foreign_owner_retirements.snapshot();
        let mut foreign_owner_panics = retirement.panics;
        let mut foreign_owner_abandonments = retirement.owner_abandonments;
        let mut resource_facts_complete = true;
        let mut owner_lifetime_unresolved = false;
        if !native_children_complete
            || retirement.panics > 0
            || retirement.owner_abandonments > 0
            || self.render_retirement_workers_started != self.render_retirement_workers_terminated
            || self.render_retirement_worker_panics > 0
            || self.render_retirement_worker_owner_abandonments > 0
            || self.render_retirement_worker_terminal_evidence_missing > 0
            || self.render_retirement_current_thread_detachments > 0
        {
            resource_facts_complete = false;
            owner_lifetime_unresolved = true;
        }
        let output = match self.output.take() {
            Some(mut output_owner) => {
                let shutdown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    output_owner.shutdown_and_wait()
                }));
                match shutdown {
                    Ok(evidence) => {
                        let drop_result =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(output_owner)
                            }));
                        if let Err(payload) = drop_result {
                            foreign_owner_panics = foreign_owner_panics.saturating_add(1);
                            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                                foreign_owner_abandonments =
                                    foreign_owner_abandonments.saturating_add(1);
                            }
                            resource_facts_complete = false;
                            owner_lifetime_unresolved = true;
                        }
                        evidence
                    }
                    Err(payload) => {
                        foreign_owner_panics = foreign_owner_panics.saturating_add(1);
                        if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            foreign_owner_abandonments =
                                foreign_owner_abandonments.saturating_add(1);
                        }
                        // The Adapter already violated its shutdown contract.
                        // Running its foreign destructor on this thread could
                        // block or panic again, so abandon it explicitly.
                        std::mem::forget(output_owner);
                        foreign_owner_abandonments = foreign_owner_abandonments.saturating_add(1);
                        resource_facts_complete = false;
                        owner_lifetime_unresolved = true;
                        RealtimeAudioOutputShutdownEvidence::default()
                    }
                }
            }
            None => {
                resource_facts_complete = false;
                owner_lifetime_unresolved = true;
                RealtimeAudioOutputShutdownEvidence::default()
            }
        };
        if self.render_workers_started != self.render_workers_terminated
            || self.render_worker_panics > 0
            || self.render_worker_owner_abandonments > 0
            || self.render_worker_terminal_evidence_missing > 0
            || self.render_current_thread_detachments > 0
            || !output.all_workers_terminated()
        {
            resource_facts_complete = false;
            owner_lifetime_unresolved = true;
        }
        AudioPlaybackShutdownEvidence {
            schema_version: 3,
            render_workers_started: self.render_workers_started,
            render_workers_terminated: self.render_workers_terminated,
            render_worker_panics: self.render_worker_panics,
            render_worker_owner_abandonments: self.render_worker_owner_abandonments,
            render_worker_terminal_evidence_missing: self.render_worker_terminal_evidence_missing,
            render_current_thread_detachments: self.render_current_thread_detachments,
            render_retirement_workers_started: self.render_retirement_workers_started,
            render_retirement_workers_terminated: self.render_retirement_workers_terminated,
            render_retirement_worker_panics: self.render_retirement_worker_panics,
            render_retirement_worker_owner_abandonments: self
                .render_retirement_worker_owner_abandonments,
            render_retirement_worker_terminal_evidence_missing: self
                .render_retirement_worker_terminal_evidence_missing,
            render_retirement_current_thread_detachments: self
                .render_retirement_current_thread_detachments,
            output,
            foreign_owner_panics,
            foreign_owner_abandonments,
            shutdown_coordinators_started: 0,
            shutdown_coordinators_terminated: 0,
            shutdown_coordinator_start_failures: 0,
            shutdown_coordinator_panics: 0,
            shutdown_coordinator_timeouts: 0,
            shutdown_coordinator_detachments: 0,
            shutdown_coordinator_spawner_panics: 0,
            shutdown_coordinator_owner_abandonments: 0,
            shutdown_resource_facts_complete_at_deadline: resource_facts_complete,
            shutdown_owner_lifetime_unresolved_at_deadline: owner_lifetime_unresolved,
        }
    }

    /// Close PCM admission and cooperatively stop Mondrian-owned render work.
    ///
    /// The concrete output's signal is captured at construction and reduced to
    /// one atomic store here. The foreign output Adapter is deliberately not
    /// called from this seam; its shutdown and destructor execute only inside
    /// a consuming closure bounded by the campaign-wide absolute deadline.
    pub fn begin_shutdown(&mut self) {
        self.retire_source_close_admission();
        self.shutdown_requested = true;
        self.invalidate_native_reprepare_output_retirement();
        if let Err(error) = self.owner_installation.revoke() {
            tracing::error!(%error, "native editor owner unavailable during audio shutdown");
        }
        self.generation_cancellation.cancel();
        self.native_control_cancellation.cancel();
        let mut pending = self.render_queue.stop();
        self.shutdown_pending_render_work.append(&mut pending);
        if let Some(work) = self.native_author_state_entry_request.take() {
            self.shutdown_pending_render_work
                .push_back(RenderWork::NativeAuthorHandoff(work));
        }
        if let Some(signal) = &self.output_shutdown_signal {
            signal.store(true, AtomicOrdering::Release);
        }
    }

    fn retire_pending_render_completions(&mut self) {
        // Stop serializes with final publication. Joined shutdown has no
        // producer; ordinary Drop admits no later successful publication.
        // Move one carrier at a time through the existing combined 256 cap.
        while let Ok(completion) = self.completion_rx.try_recv() {
            retire_render_completion(
                completion,
                &self.render_retirement_queue,
                &self.foreign_owner_retirements,
            );
        }
    }

    fn flush_shutdown_pending_render_work(&mut self) {
        let pending = std::mem::take(&mut self.shutdown_pending_render_work);
        self.handoff_retired_render_owners(pending, None);
    }

    fn handoff_retired_render_owners(
        &mut self,
        pending: VecDeque<RenderWork>,
        renderer: Option<Arc<dyn AudioPcmRenderer>>,
    ) {
        for work in &pending {
            if let RenderWork::NativeAuthorHandoff(work) = work
                && self.native_author_handoff_in_flight == Some((work.generation, work.renderer_id))
            {
                self.native_author_handoff_in_flight = None;
            }
            if let RenderWork::NativeObservations(work) = work
                && self.native_diagnostic_in_flight == Some((work.generation, work.renderer_id))
            {
                self.native_diagnostic_in_flight = None;
            }
        }
        let renderers = renderer.map_or_else(VecDeque::new, |renderer| VecDeque::from([renderer]));
        enqueue_retired_render_owners(
            &self.render_retirement_queue,
            &self.foreign_owner_retirements,
            RetiredRenderOwners {
                pending,
                renderers,
                errors: VecDeque::new(),
                native_author_requests: VecDeque::new(),
            },
        );
    }

    /// Consume Audio Playback through one absolute qualification deadline.
    ///
    /// Foreign device teardown is isolated in a tracked coordinator so a
    /// broken Adapter produces timeout/detach evidence instead of hanging the
    /// caller past the campaign-wide deadline.
    pub fn shutdown_until(self, deadline: Instant) -> AudioPlaybackShutdownEvidence {
        self.shutdown_until_with_spawner(deadline, |work| {
            thread::Builder::new()
                .name("mondrian-audio-endurance-shutdown".to_owned())
                .spawn(work)
        })
    }

    fn shutdown_until_with_spawner<F>(
        mut self,
        deadline: Instant,
        spawn: F,
    ) -> AudioPlaybackShutdownEvidence
    where
        F: FnOnce(
            AudioPlaybackShutdownTask,
        ) -> io::Result<JoinHandle<AudioPlaybackShutdownCoordinatorResult>>,
    {
        self.begin_shutdown();
        let owner = Arc::new(Mutex::new(Some(self)));
        let coordinator_owner = Arc::clone(&owner);
        let work: AudioPlaybackShutdownTask = Box::new(move || {
            let shutdown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Some(owner) = coordinator_owner.lock().take() else {
                    return AudioPlayback::coordinator_failure(0, 0, 0, 0, 0, 0, 0, 1);
                };
                owner.shutdown_and_wait()
            }));
            let evidence = match shutdown {
                Ok(evidence) => evidence,
                Err(payload) => {
                    let owner_abandonments =
                        u32::from(dispose_canonical_or_abandon_opaque_panic_payload(payload));
                    AudioPlayback::coordinator_failure(0, 0, 0, 1, 0, 0, 0, owner_abandonments)
                }
            };
            AudioPlaybackShutdownCoordinatorResult { evidence, completed_at: Instant::now() }
        });
        let coordinator = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| spawn(work)));
        let coordinator = match coordinator {
            Ok(Ok(coordinator)) => coordinator,
            Ok(Err(error)) => {
                let (_kind, error_owner_abandoned) = abandon_io_error(error);
                let owner_abandonments = abandon_retained_audio_playback_owner(&owner)
                    .saturating_add(u32::from(error_owner_abandoned));
                return AudioPlayback::coordinator_failure(0, 0, 1, 0, 0, 0, 0, owner_abandonments);
            }
            Err(payload) => {
                let payload_abandoned =
                    u32::from(dispose_canonical_or_abandon_opaque_panic_payload(payload));
                let owner_abandonments =
                    abandon_retained_audio_playback_owner(&owner).saturating_add(payload_abandoned);
                return AudioPlayback::coordinator_failure(0, 0, 1, 0, 0, 0, 1, owner_abandonments);
            }
        };

        loop {
            if coordinator.is_finished() {
                break;
            }
            if Instant::now() >= deadline {
                if coordinator.is_finished() {
                    continue;
                }
                drop(coordinator);
                let retained_owner_abandonments = abandon_retained_audio_playback_owner(&owner);
                return AudioPlayback::coordinator_failure(
                    1,
                    0,
                    0,
                    0,
                    1,
                    1,
                    0,
                    retained_owner_abandonments,
                );
            }
            thread::sleep(Duration::from_millis(1));
        }

        match coordinator.join() {
            Ok(result) => {
                let mut evidence = result.evidence;
                evidence.shutdown_coordinators_started = 1;
                evidence.shutdown_coordinators_terminated = 1;
                let retained_owner_abandonments = abandon_retained_audio_playback_owner(&owner);
                evidence.shutdown_coordinator_owner_abandonments = evidence
                    .shutdown_coordinator_owner_abandonments
                    .saturating_add(retained_owner_abandonments);
                if retained_owner_abandonments > 0 {
                    evidence.shutdown_resource_facts_complete_at_deadline = false;
                    evidence.shutdown_owner_lifetime_unresolved_at_deadline = true;
                }
                if result.completed_at > deadline {
                    evidence.shutdown_coordinator_timeouts =
                        evidence.shutdown_coordinator_timeouts.saturating_add(1);
                    evidence.shutdown_resource_facts_complete_at_deadline = false;
                    evidence.shutdown_owner_lifetime_unresolved_at_deadline = true;
                }
                evidence
            }
            Err(payload) => {
                let payload_abandoned =
                    u32::from(dispose_canonical_or_abandon_opaque_panic_payload(payload));
                let owner_abandonments =
                    abandon_retained_audio_playback_owner(&owner).saturating_add(payload_abandoned);
                AudioPlayback::coordinator_failure(
                    1,
                    1,
                    0,
                    1,
                    u32::from(Instant::now() > deadline),
                    0,
                    0,
                    owner_abandonments,
                )
            }
        }
    }

    fn coordinator_failure(
        started: u32,
        terminated: u32,
        start_failures: u32,
        panics: u32,
        timeouts: u32,
        detachments: u32,
        spawner_panics: u32,
        owner_abandonments: u32,
    ) -> AudioPlaybackShutdownEvidence {
        AudioPlaybackShutdownEvidence {
            schema_version: 3,
            shutdown_coordinators_started: started,
            shutdown_coordinators_terminated: terminated,
            shutdown_coordinator_start_failures: start_failures,
            shutdown_coordinator_panics: panics,
            shutdown_coordinator_timeouts: timeouts,
            shutdown_coordinator_detachments: detachments,
            shutdown_coordinator_spawner_panics: spawner_panics,
            shutdown_coordinator_owner_abandonments: owner_abandonments,
            shutdown_resource_facts_complete_at_deadline: false,
            shutdown_owner_lifetime_unresolved_at_deadline: true,
            ..AudioPlaybackShutdownEvidence::default()
        }
    }

    fn stop_render_worker(&mut self) {
        self.begin_shutdown();
        let Some(worker) = self.render_worker.take() else {
            return;
        };
        self.join_render_worker(worker);
    }

    /// Request ordinary-drop shutdown without waiting for renderer code.
    ///
    /// Returns `true` when a still-running worker was detached. In that case
    /// the started worker intentionally remains absent from the terminated
    /// count, preventing this path from looking like qualified clean closure.
    fn stop_render_worker_without_waiting(&mut self) -> bool {
        self.begin_shutdown();
        let Some(worker) = self.render_worker.take() else {
            return false;
        };
        if worker.is_finished() {
            self.join_render_worker(worker);
            false
        } else {
            drop(worker);
            true
        }
    }

    fn stop_render_retirement_worker(&mut self) {
        self.render_retirement_queue.stop();
        for worker in std::mem::take(&mut self.render_retirement_workers) {
            self.join_render_retirement_worker(worker);
        }
        self.abandon_pending_render_retirements();
    }

    fn stop_render_retirement_worker_without_waiting(&mut self) -> bool {
        self.render_retirement_queue.stop();
        let mut detached = false;
        for worker in std::mem::take(&mut self.render_retirement_workers) {
            if worker.handle.is_finished() {
                self.join_render_retirement_worker(worker);
            } else {
                drop(worker);
                detached = true;
            }
        }
        self.abandon_pending_render_retirements();
        detached
    }

    fn abandon_pending_render_retirements(&mut self) {
        let pending = self.render_retirement_queue.take_pending();
        let owner_units = pending
            .iter()
            .map(RetiredRenderOwners::owner_units)
            .fold(0_usize, usize::saturating_add);
        if owner_units == 0 {
            return;
        }
        for retired in pending {
            std::mem::forget(retired);
        }
        self.render_retirement_queue.mark_faulted();
        self.foreign_owner_retirements.record(ForeignOwnerRetirementEvidence {
            panics: 0,
            owner_abandonments: owner_units.min(u32::MAX as usize) as u32,
        });
    }

    fn join_render_retirement_worker(
        &mut self,
        worker: RenderOwnerRetirementWorker,
    ) -> RenderWorkerJoinOutcome {
        let RenderOwnerRetirementWorker { handle: worker, terminal } = worker;
        let outcome = if worker.thread().id() == thread::current().id() {
            drop(worker);
            RenderWorkerJoinOutcome::CurrentThreadSkipped
        } else {
            match worker.join() {
                Ok(()) => match terminal.load(AtomicOrdering::Acquire) {
                    RENDER_WORKER_TERMINAL_NORMAL => RenderWorkerJoinOutcome::Terminated,
                    RENDER_WORKER_TERMINAL_PANICKED => RenderWorkerJoinOutcome::Panicked,
                    RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED => {
                        self.render_retirement_worker_owner_abandonments =
                            self.render_retirement_worker_owner_abandonments.saturating_add(1);
                        RenderWorkerJoinOutcome::Panicked
                    }
                    _ => RenderWorkerJoinOutcome::TerminalEvidenceMissing,
                },
                Err(payload) => {
                    if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                        self.render_retirement_worker_owner_abandonments =
                            self.render_retirement_worker_owner_abandonments.saturating_add(1);
                    }
                    RenderWorkerJoinOutcome::Panicked
                }
            }
        };
        match outcome {
            RenderWorkerJoinOutcome::Terminated => {
                self.render_retirement_workers_terminated =
                    self.render_retirement_workers_terminated.saturating_add(1);
            }
            RenderWorkerJoinOutcome::Panicked => {
                self.render_retirement_workers_terminated =
                    self.render_retirement_workers_terminated.saturating_add(1);
                self.render_retirement_worker_panics =
                    self.render_retirement_worker_panics.saturating_add(1);
            }
            RenderWorkerJoinOutcome::TerminalEvidenceMissing => {
                self.render_retirement_workers_terminated =
                    self.render_retirement_workers_terminated.saturating_add(1);
                self.render_retirement_worker_terminal_evidence_missing =
                    self.render_retirement_worker_terminal_evidence_missing.saturating_add(1);
            }
            RenderWorkerJoinOutcome::CurrentThreadSkipped => {
                self.render_retirement_current_thread_detachments =
                    self.render_retirement_current_thread_detachments.saturating_add(1);
            }
        }
        outcome
    }

    fn join_render_worker(&mut self, worker: JoinHandle<()>) -> RenderWorkerJoinOutcome {
        let outcome = if worker.thread().id() == thread::current().id() {
            drop(worker);
            RenderWorkerJoinOutcome::CurrentThreadSkipped
        } else {
            match worker.join() {
                Ok(()) => match self.render_worker_terminal.load(AtomicOrdering::Acquire) {
                    RENDER_WORKER_TERMINAL_NORMAL => RenderWorkerJoinOutcome::Terminated,
                    RENDER_WORKER_TERMINAL_PANICKED => RenderWorkerJoinOutcome::Panicked,
                    RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED => {
                        self.render_worker_owner_abandonments =
                            self.render_worker_owner_abandonments.saturating_add(1);
                        RenderWorkerJoinOutcome::Panicked
                    }
                    _ => RenderWorkerJoinOutcome::TerminalEvidenceMissing,
                },
                Err(payload) => {
                    if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                        self.render_worker_owner_abandonments =
                            self.render_worker_owner_abandonments.saturating_add(1);
                    }
                    RenderWorkerJoinOutcome::Panicked
                }
            }
        };
        match outcome {
            RenderWorkerJoinOutcome::Terminated => {
                self.render_workers_terminated = self.render_workers_terminated.saturating_add(1);
            }
            RenderWorkerJoinOutcome::Panicked => {
                self.render_workers_terminated = self.render_workers_terminated.saturating_add(1);
                self.render_worker_panics = self.render_worker_panics.saturating_add(1);
            }
            RenderWorkerJoinOutcome::TerminalEvidenceMissing => {
                self.render_workers_terminated = self.render_workers_terminated.saturating_add(1);
                self.render_worker_terminal_evidence_missing =
                    self.render_worker_terminal_evidence_missing.saturating_add(1);
            }
            RenderWorkerJoinOutcome::CurrentThreadSkipped => {
                self.render_current_thread_detachments =
                    self.render_current_thread_detachments.saturating_add(1);
            }
        }
        outcome
    }

    /// Install one immutable timeline PCM Adapter and start a new generation at `anchor`.
    pub fn prepare(
        &mut self,
        anchor: AudioSamplePosition,
        renderer: Arc<dyn AudioPcmRenderer>,
        continuity_model: AudioPcmContinuityModel,
    ) -> Result<(), AudioPlaybackError> {
        self.prepare_with_loop(anchor, renderer, continuity_model, None)
    }

    /// Install one PCM renderer with a frozen projection from output position
    /// to project position. Output cursors continue across the loop boundary,
    /// and the renderer handles each explicit `AudioPcmContinuity::Wrap`.
    pub fn prepare_with_loop(
        &mut self,
        anchor: AudioSamplePosition,
        renderer: Arc<dyn AudioPcmRenderer>,
        continuity_model: AudioPcmContinuityModel,
        loop_range: Option<mondrian_core::AudioSampleLoop>,
    ) -> Result<(), AudioPlaybackError> {
        self.observe_native_child_settlement(&renderer);
        if let Err(error) = self
            .validate_reprime_anchor_pure(anchor)
            .and_then(|()| {
                loop_range.map_or(Ok(()), |range| self.validate_sample_anchor(range.start()))
            })
            .and_then(|()| self.ensure_source_close_idle())
            .and_then(|()| self.ensure_render_execution_available())
            .and_then(|()| self.validate_reprime_output())
        {
            self.handoff_retired_render_owners(VecDeque::new(), Some(renderer));
            return Err(error);
        }
        // Same-source transport changes do not replace an in-progress native
        // state entry. Its actual registered materialization and claim remain
        // authoritative until the exact installation/Ack completes.
        if self.owner_installation.current_claim()?.is_some()
            && self.renderer.as_ref().is_some_and(|current| {
                Arc::ptr_eq(&current.owner, &renderer)
                    && current.continuity_model == continuity_model
                    && current.loop_range == loop_range
            })
        {
            // Same-Source prepare is the retained resume path. Public reprime
            // remains an explicit fresh-seek operation with its original PCM duty.
            let policy = if matches!(
                self.native_control_hold,
                Some(NativeControlHold::Reprepare { .. })
            ) || self.render_queue.batch_busy()
            {
                PcmRetirementPolicy::PreserveNativeHold
            } else {
                PcmRetirementPolicy::FreshContinuity
            };
            return self.reprime_with_policy(anchor, policy);
        }
        if self.render_queue.batch_busy() {
            self.handoff_retired_render_owners(VecDeque::new(), Some(renderer));
            return Err(AudioOwnerInstallationError::Superseded.into());
        }
        let project_start = loop_range.map_or(anchor.sample(), |range| {
            range.project_sample(anchor.sample())
        });
        let project_anchor = AudioSamplePosition::new(project_start, anchor.rate());
        let entry = continuity_model.validate_fresh_entry(project_anchor).and_then(|()| {
            loop_range.map_or(Ok(()), |range| {
                continuity_model.validate_fresh_entry(range.start())
            })
        });
        if let Err(error) = entry {
            self.handoff_retired_render_owners(VecDeque::new(), Some(renderer));
            return Err(error);
        }
        if loop_range.is_some()
            && let Err(error) = self.pcm_journal.reserve_loop_windows(self.config)
        {
            self.handoff_retired_render_owners(VecDeque::new(), Some(renderer));
            return Err(AudioPlaybackError::LoopPcmReservation(error));
        }
        let (supported, diagnostics_supported) =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let diagnostics_supported = renderer.native_observations_supported();
                if let Some(verifier) = renderer.owner_installation_verifier() {
                    if !self.owner_installation.owns_registration(&verifier.registration()) {
                        return Err(AudioOwnerInstallationError::WrongRegistration);
                    }
                    Ok((true, diagnostics_supported))
                } else {
                    let (_, verifier) = self.owner_installation.register()?;
                    renderer
                        .bind_owner_installation(verifier)
                        .map(|supported| (supported, diagnostics_supported))
                }
            })) {
                Ok(Ok(supported)) => supported,
                Ok(Err(error)) => {
                    self.handoff_retired_render_owners(VecDeque::new(), Some(renderer));
                    return Err(error.into());
                }
                Err(payload) => {
                    dispose_canonical_or_abandon_opaque_panic_payload(payload);
                    self.handoff_retired_render_owners(VecDeque::new(), Some(renderer));
                    return Err(AudioPlaybackError::OwnerRegistrationPanicked);
                }
            };
        self.reprime_prevalidated(
            anchor,
            false,
            Some(PreparedAudioPcmRenderer {
                materialization_id: mondrian_core::AudioPcmRendererMaterializationId::new(),
                owner: renderer,
                continuity_model,
                loop_range,
                native_owner_binding_supported: supported,
                native_observations_supported: diagnostics_supported,
            }),
            PcmRetirementPolicy::FreshContinuity,
        )?;
        self.native_control_hold = None;
        self.native_control_output_retirement = None;
        self.render_blocked = false;
        Ok(())
    }

    /// The exact installed source allowed to supply native input labels now.
    pub fn native_port_names_source(&self) -> Option<AudioNativePortNamesSource> {
        if self.render_execution_unavailable
            || self.shutdown_requested
            || self.source_close_admission.is_some()
            || self.native_control_hold.is_some()
        {
            return None;
        }
        let renderer = self.renderer.as_ref()?;
        let claim = self.owner_installation.current_claim().ok()??;
        Some(AudioNativePortNamesSource {
            renderer_id: renderer.materialization_id,
            generation: self.generation,
            installation_generation: claim.generation(),
        })
    }

    /// Queue one read on the existing bounded serial observation lane.
    pub fn request_native_port_names(
        &mut self,
        query: mondrian_core::NativeAudioPortNamesQuery,
    ) -> bool {
        if self.native_diagnostic_in_flight.is_some() {
            return false;
        }
        let Some(source) = self.native_port_names_source() else {
            return false;
        };
        let renderer = self.renderer.as_ref().expect("current source has a renderer");
        let work = RenderWork::NativeObservations(NativeObservationWork {
            generation: source.generation,
            renderer_id: source.renderer_id,
            renderer: Arc::clone(&renderer.owner),
            cancellation: self.generation_cancellation.clone(),
            installation_generation: Some(source.installation_generation),
            operation: NativeObservationOperation::PortNames(Box::new(query)),
        });
        match self.render_queue.push(work) {
            Ok(()) => {
                self.native_diagnostic_in_flight = Some((source.generation, source.renderer_id));
                true
            }
            Err(rejected) => {
                self.handoff_retired_render_owners(VecDeque::from([rejected]), None);
                false
            }
        }
    }

    /// Number of already-drained records rejected after renderer/generation supersession.
    /// This explicit delivery loss is distinct from the native producer's queue loss.
    pub const fn native_diagnostic_discarded_records(&self) -> u64 {
        self.native_diagnostic_discarded_records
    }

    fn schedule_native_diagnostics(&mut self, events: &mut Vec<AudioPlaybackEvent>) {
        if self.render_execution_unavailable
            || self.shutdown_requested
            || self.source_close_admission.is_some()
            || self.native_diagnostic_in_flight.is_some()
        {
            return;
        }
        let now = Instant::now();
        if matches!(self.native_observation_schedule, NativeObservationSchedule::After(next) if now < next)
        {
            return;
        }
        let next = now.checked_add(Duration::from_millis(250)).map_or(
            NativeObservationSchedule::Ready,
            NativeObservationSchedule::After,
        );
        let Some(renderer) =
            self.renderer.as_ref().filter(|renderer| renderer.native_observations_supported)
        else {
            return;
        };
        let identity = (self.generation, renderer.materialization_id);
        let installation_generation = match self.owner_installation.current_claim() {
            Ok(claim) => claim.map(|claim| claim.generation()),
            Err(_) => {
                self.native_observation_schedule = next;
                events.push(AudioPlaybackEvent::NativeObservationPollRefused {
                    renderer_id: identity.1,
                    generation: identity.0,
                    reason: AudioNativeObservationPollRefusal::InstallationUnavailable,
                });
                return;
            }
        };
        let priority = match self.native_observation_schedule {
            NativeObservationSchedule::Observe(target)
                if Some(target.installed_generation) == installation_generation =>
            {
                Some(Box::new(target))
            }
            _ => None,
        };
        let work = RenderWork::NativeObservations(NativeObservationWork {
            generation: identity.0,
            renderer_id: identity.1,
            renderer: Arc::clone(&renderer.owner),
            cancellation: self.generation_cancellation.clone(),
            installation_generation,
            operation: NativeObservationOperation::Poll(priority),
        });
        match self.render_queue.push(work) {
            Ok(()) => {
                self.native_diagnostic_in_flight = Some(identity);
                self.native_observation_schedule = next;
            }
            Err(work) => self.handoff_retired_render_owners(VecDeque::from([work]), None),
        }
    }

    /// Compare the actual installed owner, without calling the renderer or
    /// granting native/author permission. Aliases retain the same identity.
    pub fn matches_source(&self, renderer: &Arc<dyn AudioPcmRenderer>) -> bool {
        self.renderer
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.owner, renderer))
    }

    /// Compare a retained weak identity without acquiring a strong owner.
    /// An absent or different slot is false; no renderer callback is invoked.
    pub fn matches_source_weak(&self, expected: &std::sync::Weak<dyn AudioPcmRenderer>) -> bool {
        self.renderer.as_ref().is_some_and(|current| {
            std::sync::Weak::ptr_eq(&Arc::downgrade(&current.owner), expected)
        })
    }

    /// Pure current-slot availability; no native or author permission is issued.
    pub fn native_editor_source_available(&self) -> bool {
        self.renderer.is_some()
    }

    /// Queue one explicit query from an actually opened current surface. The
    /// parent ticket correlates only this asynchronous request, not native work.
    pub fn request_native_parameter_query(
        &mut self,
        ticket: std::num::NonZeroU64,
        query: mondrian_core::NativeAudioParameterQuery,
    ) -> Result<Result<(), mondrian_core::NativeAudioParameterQueryRefusal>, AudioPlaybackError>
    {
        use mondrian_core::NativeAudioParameterQueryRefusal as Refusal;
        self.ensure_source_close_idle()?;
        self.ensure_render_execution_available()?;
        if query.parameter.storage_owner().capacity() > 255 {
            return Ok(Err(Refusal::ParameterUnavailable));
        }
        if self.native_parameter_query_pending.is_some() || self.native_control_hold.is_some() {
            return Ok(Err(Refusal::Busy));
        }
        let Some(renderer) = self.renderer.as_ref() else {
            return Ok(Err(Refusal::Unavailable));
        };
        let Some(claim) = self.owner_installation.current_claim()? else {
            return Ok(Err(Refusal::Unavailable));
        };
        if claim.generation() != query.target.installed_generation
            || self.native_editor_attachment != Some((renderer.materialization_id, query.target))
        {
            return Ok(Err(Refusal::OwnerChanged));
        }
        let pending = NativeParameterQueryPending {
            ticket,
            generation: self.generation,
            renderer_id: renderer.materialization_id,
            query: query.clone(),
        };
        let work = RenderWork::NativeParameterQuery(Box::new(NativeParameterQueryWork {
            ticket,
            generation: self.generation,
            renderer_id: renderer.materialization_id,
            renderer: Arc::clone(&renderer.owner),
            claim,
            cancellation: self.generation_cancellation.clone(),
            query,
        }));
        if let Err(work) = self.render_queue.push(work) {
            self.handoff_retired_render_owners(VecDeque::from([work]), None);
            return Ok(Err(Refusal::Busy));
        }
        self.native_parameter_query_pending = Some(pending);
        Ok(Ok(()))
    }

    // Complete accepted parent work even if its queued native request was
    // retired without execution. Keep one bounded pending request until Poll
    // emits its terminal event; an older worker reply cannot release a new one.
    fn cancel_stale_native_parameter_query(&mut self, events: &mut Vec<AudioPlaybackEvent>) {
        let stale = self.native_parameter_query_pending.as_ref().is_some_and(|pending| {
            self.shutdown_requested
                || self.render_execution_unavailable
                || self.native_control_hold.is_some()
                || pending.generation != self.generation
                || self
                    .renderer
                    .as_ref()
                    .is_none_or(|renderer| renderer.materialization_id != pending.renderer_id)
                || self.native_editor_attachment
                    != Some((pending.renderer_id, pending.query.target))
        });
        if stale {
            let pending = self.native_parameter_query_pending.take().expect("stale pending query");
            events.push(AudioPlaybackEvent::NativeParameterQueryCompleted {
                ticket: pending.ticket,
                renderer_id: pending.renderer_id,
                generation: pending.generation,
                query: pending.query,
                completion: AudioNativeParameterQueryCompletion::Cancelled,
            });
        }
    }
    /// Queue one closed editor intent through the existing bounded render work.
    /// This performs no foreign Runtime getter or DSP mutex wait on the caller;
    /// current metadata only admits queuing, never native or author permission.
    pub fn request_native_audio_editor(
        &mut self,
        intent: mondrian_core::NativeAudioEditorControlIntent,
    ) -> Result<mondrian_core::NativeAudioEditorControlSubmission, AudioPlaybackError> {
        use mondrian_core::{
            NativeAudioEditorControlRefusal as Refusal,
            NativeAudioEditorControlSubmission as Submission,
        };
        self.ensure_source_close_idle()?;
        self.ensure_render_execution_available()?;
        if (self.has_retained_native_reprepare() || self.native_editor_cleanup_target().is_some())
            && !matches!(
                intent,
                mondrian_core::NativeAudioEditorControlIntent::Close { .. }
            )
        {
            return Ok(Submission::Refused(Refusal::ConfigurationPending));
        }
        let Some(renderer) = self.renderer.as_ref() else {
            return Ok(Submission::Refused(Refusal::NotInstalled));
        };
        let Some(claim) = self.owner_installation.current_claim()? else {
            return Ok(Submission::Refused(Refusal::NotInstalled));
        };
        if let Some(target) = intent.expected_target()
            && claim.generation() != target.installed_generation
        {
            let retained_attachment = matches!(
                intent,
                mondrian_core::NativeAudioEditorControlIntent::Close { .. }
            ) && self.native_editor_attachment
                == Some((renderer.materialization_id, target));
            if !retained_attachment {
                return Ok(Submission::Refused(Refusal::OwnerChanged));
            }
        }
        let work = RenderWork::NativeEditor(Box::new(NativeEditorWork {
            renderer_id: renderer.materialization_id,
            renderer: Arc::clone(&renderer.owner),
            claim,
            cancellation: self.native_control_cancellation.clone(),
            intent,
        }));
        if let Err(work) = self.render_queue.push(work) {
            self.handoff_retired_render_owners(VecDeque::from([work]), None);
            return Ok(Submission::Refused(Refusal::WorkerUnavailable));
        }
        Ok(Submission::Queued)
    }

    /// Latest editor binding outcome for the current installed Source.
    /// Absence means unsupported or queued, never permission for an author edit.
    pub const fn native_owner_binding_status(&self) -> Option<AudioPcmNativeOwnerBindingStatus> {
        self.native_owner_binding_status
    }

    /// Remove timeline PCM rendering and invalidate all outstanding work.
    pub fn clear_source(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        self.ensure_source_close_idle()?;
        self.validate_reprime_anchor_pure(anchor)?;
        self.ensure_render_execution_available()?;
        self.validate_reprime_output()?;
        self.reprime_prevalidated(anchor, false, None, PcmRetirementPolicy::FreshContinuity)?;
        self.native_control_hold = None;
        self.native_control_output_retirement = None;
        self.render_blocked = false;
        Ok(())
    }

    /// Invalidate outstanding work and restart PCM scheduling at an exact timeline anchor.
    pub fn reprime(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        self.reprime_with_policy(anchor, PcmRetirementPolicy::FreshContinuity)
    }

    fn reprime_with_policy(
        &mut self,
        anchor: AudioSamplePosition,
        pcm_policy: PcmRetirementPolicy,
    ) -> Result<(), AudioPlaybackError> {
        self.ensure_source_close_idle()?;
        self.validate_reprime_anchor_pure(anchor)?;
        self.ensure_render_execution_available()?;
        self.validate_reprime_output()?;
        if self.render_queue.batch_busy()
            && matches!(pcm_policy, PcmRetirementPolicy::FreshContinuity)
        {
            return Err(AudioOwnerInstallationError::Superseded.into());
        }
        if matches!(
            self.native_control_hold,
            Some(
                NativeControlHold::EditorCleanupPending(_)
                    | NativeControlHold::EditorDetachedAwaitingQuiescence(_)
            )
        ) {
            return Err(AudioPlaybackError::NativeEditorCleanupPending);
        }
        if matches!(
            self.native_control_hold,
            Some(NativeControlHold::AuthorStateEntry { .. })
        ) {
            self.next_start_sample = anchor.sample();
            self.generation_render_anchor = Some(anchor);
            return Ok(());
        }
        if let Some(renderer) = &self.renderer {
            renderer.validate_fresh_entry(anchor)?;
        }
        self.consecutive_render_generation_failures = 0;
        self.render_blocked = self.native_control_hold.is_some();
        self.reprime_prevalidated(anchor, false, self.renderer.clone(), pcm_policy)?;
        if matches!(
            self.native_control_hold,
            Some(NativeControlHold::EditorCleanupCompletePaused(_))
        ) {
            self.native_control_hold = None;
            self.native_control_output_retirement = None;
            self.render_blocked = false;
        }
        Ok(())
    }

    /// Close output and retire outstanding PCM without admitting a fresh Enter.
    /// The installed Source and its native controls remain owned. A later
    /// explicit prepare/reprime must still satisfy that Source's entry contract.
    pub fn suspend(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        self.ensure_source_close_idle()?;
        self.validate_reprime_anchor_pure(anchor)?;
        self.ensure_render_execution_available()?;
        self.validate_reprime_output()?;
        self.suspend_prevalidated(anchor)
    }

    /// Retire discontinuous PCM, restarting only when the current Source can
    /// enter at this actual anchor. Success may leave rendering blocked; it
    /// never keeps a failed generation active or substitutes another anchor.
    pub fn recover_at(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        self.ensure_source_close_idle()?;
        self.validate_reprime_anchor_pure(anchor)?;
        self.ensure_render_execution_available()?;
        self.validate_reprime_output()?;
        if self.recover_prevalidated(anchor, true)? == AudioRenderRecoveryDisposition::Reprime {
            self.consecutive_render_generation_failures = 0;
        }
        Ok(())
    }

    fn suspend_prevalidated(
        &mut self,
        anchor: AudioSamplePosition,
    ) -> Result<(), AudioPlaybackError> {
        self.reprime_prevalidated(
            anchor,
            false,
            self.renderer.clone(),
            PcmRetirementPolicy::Suspend,
        )
    }

    fn recover_prevalidated(
        &mut self,
        anchor: AudioSamplePosition,
        recovery_preroll: bool,
    ) -> Result<AudioRenderRecoveryDisposition, AudioPlaybackError> {
        // Eligibility is a pure decision before retirement, not a fallible
        // admission after a completion/device event has already been consumed.
        let entry_refusal = self
            .renderer
            .as_ref()
            .and_then(|renderer| renderer.validate_fresh_entry(anchor).err());
        if self.source_close_admission.is_some()
            || self.native_control_hold.is_some()
            || entry_refusal.is_some()
        {
            self.suspend_prevalidated(anchor)?;
            if let Some(error) = entry_refusal {
                tracing::warn!(%error, "PCM retired without admitting an unsupported fresh entry");
            }
            return Ok(AudioRenderRecoveryDisposition::Blocked);
        }
        self.reprime_prevalidated(
            anchor,
            recovery_preroll,
            self.renderer.clone(),
            PcmRetirementPolicy::FreshContinuity,
        )?;
        Ok(AudioRenderRecoveryDisposition::Reprime)
    }

    /// Validate an already-resolved sample anchor without changing any state.
    ///
    /// App transport can use this preflight before committing another Module's
    /// state. Timeline-to-sample lowering remains an upstream transport
    /// responsibility; this method only enforces the Media-side contract.
    pub fn validate_anchor(&self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        self.ensure_source_close_idle()?;
        self.validate_reprime_anchor_pure(anchor)?;
        self.ensure_render_execution_available()?;
        self.validate_reprime_output()
    }

    /// Request destruction and normal reopen of the exact current concrete
    /// stream through the production device worker.
    #[cfg(feature = "validation")]
    pub fn request_controlled_output_recycle(
        &self,
        expected_stream_generation: u64,
    ) -> Result<(), AudioPlaybackValidationError> {
        self.output.request_controlled_recycle(expected_stream_generation)
    }

    fn render_retirement_unavailable(&self) -> bool {
        self.render_retirement_faulted.load(AtomicOrdering::Acquire)
            || self.render_retirement_workers.is_empty()
            || self.render_retirement_workers.iter().any(|worker| worker.handle.is_finished())
    }

    fn ensure_render_execution_available(&self) -> Result<(), AudioPlaybackError> {
        if self.render_execution_unavailable
            || self.shutdown_requested
            || self.render_queue.batch_poisoned()
            || self.render_retirement_unavailable()
            || self.render_worker.as_ref().is_none_or(JoinHandle::is_finished)
        {
            Err(AudioPlaybackError::ExecutionUnavailable)
        } else {
            Ok(())
        }
    }

    fn validate_reprime_anchor_pure(
        &self,
        anchor: AudioSamplePosition,
    ) -> Result<(), AudioPlaybackError> {
        self.validate_sample_anchor(anchor)?;
        self.generation.checked_add(1).ok_or(AudioPlaybackError::CoordinateOverflow)?;
        Ok(())
    }

    fn validate_reprime_output(&self) -> Result<(), AudioPlaybackError> {
        self.validate_output_contract()?;
        self.output.validate_deactivation()?;
        Ok(())
    }

    fn external_output_retirement_pending(
        &self,
        output_snapshot: Option<RealtimeAudioOutputSnapshot>,
    ) -> Result<bool, AudioPlaybackError> {
        let Some(snapshot) = output_snapshot.filter(|snapshot| !snapshot.active) else {
            return Ok(false);
        };
        if !self
            .stream_media_anchor
            .is_some_and(|(stream_generation, _)| stream_generation == snapshot.stream_generation)
        {
            return Ok(false);
        }
        let token = self.quiescence_token.ok_or(AudioPlaybackError::MissingQuiescenceToken)?;
        match self.output.is_quiescent(token) {
            Err(RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                token_revision,
                current_revision,
            }) if current_revision > token_revision => Ok(true),
            Ok(_) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn validate_poll_arithmetic(
        &self,
        mode: AudioPlaybackMode,
        authority: AudioSamplePosition,
    ) -> Result<AudioPlaybackPollPreflight, AudioPlaybackError> {
        self.validate_sample_anchor(authority)?;
        self.validate_output_contract()?;
        self.output.validate_deactivation()?;
        self.generation
            .checked_add(MAX_GENERATION_ROTATIONS_PER_POLL)
            .ok_or(AudioPlaybackError::CoordinateOverflow)?;
        let chunk_frames = i64::try_from(self.config.chunk_frames)
            .map_err(|_| AudioPlaybackError::CoordinateOverflow)?;
        let maximum_admissions = i64::try_from(self.config.max_in_flight)
            .map_err(|_| AudioPlaybackError::CoordinateOverflow)?;
        let maximum_sample_span = chunk_frames
            .checked_mul(maximum_admissions)
            .ok_or(AudioPlaybackError::CoordinateOverflow)?;
        self.next_start_sample
            .checked_add(maximum_sample_span)
            .ok_or(AudioPlaybackError::CoordinateOverflow)?;
        authority
            .sample()
            .checked_add(maximum_sample_span)
            .ok_or(AudioPlaybackError::CoordinateOverflow)?;
        let output_snapshot = self.output.snapshot();
        let external_output_retirement_pending =
            self.external_output_retirement_pending(output_snapshot)?;
        // The owner trims PCM to the predicted audible activation point, not
        // the earlier wall-clock poll. The host delay names the callback tail;
        // it is also the first-frame time of the next equal-sized callback.
        let activation_authority = match output_snapshot {
            Some(snapshot)
                if mode.permits_consumption()
                    && !snapshot.active
                    && !external_output_retirement_pending =>
            {
                match (
                    snapshot.last_callback_playback_delay,
                    snapshot.last_callback_age,
                ) {
                    (Some(delay), Some(age)) if snapshot.callback_count > 0 => {
                        let lead_frames = delay
                            .saturating_sub(age)
                            .as_nanos()
                            .checked_mul(u128::from(self.config.sample_rate))
                            .ok_or(AudioPlaybackError::CoordinateOverflow)?
                            .div_ceil(1_000_000_000);
                        let lead_frames = i64::try_from(lead_frames)
                            .map_err(|_| AudioPlaybackError::CoordinateOverflow)?;
                        let sample = authority
                            .sample()
                            .checked_add(lead_frames)
                            .ok_or(AudioPlaybackError::CoordinateOverflow)?;
                        sample
                            .checked_add(maximum_sample_span)
                            .ok_or(AudioPlaybackError::CoordinateOverflow)?;
                        Some(AudioSamplePosition::new(sample, authority.rate()))
                    }
                    _ => None,
                }
            }
            _ => Some(authority),
        };
        // A PCM hold must still drain native completions. Catch-up is an
        // admission bound for runnable PCM, not a prerequisite for settling
        // the control work that can release the hold.
        let elapsed_skip_frames = if mode.renders_pcm()
            && !self.render_blocked
            && !external_output_retirement_pending
            && output_snapshot.is_some_and(|snapshot| !snapshot.active)
        {
            self.generation_render_anchor
                .map(|render_anchor| {
                    activation_authority.unwrap_or(authority).samples_since(render_anchor)
                })
                .transpose()?
                .and_then(|delta| usize::try_from(delta).ok())
                .and_then(|elapsed| elapsed.checked_sub(self.output_discarded_frames))
        } else {
            None
        };
        let capacity_frames = self.output.capacity_frames().unwrap_or(
            output_capacity_frames(self.config.sample_rate)
                .ok_or(AudioPlaybackError::CoordinateOverflow)?,
        );
        if let Some(skip_frames) = elapsed_skip_frames {
            let activation_frames = skip_frames
                .checked_add(self.config.preroll_frames)
                .ok_or(AudioPlaybackError::CoordinateOverflow)?;
            if activation_frames > capacity_frames {
                return Err(AudioPlaybackError::HiddenPrerollExceedsOutputCapacity {
                    skip_frames,
                    preroll_frames: self.config.preroll_frames,
                    capacity_frames,
                });
            }
        }
        let admission_target_frames = elapsed_skip_frames
            .unwrap_or(0)
            .checked_add(self.config.high_watermark_frames)
            .ok_or(AudioPlaybackError::CoordinateOverflow)?
            .min(capacity_frames);
        Ok(AudioPlaybackPollPreflight {
            authority,
            activation_authority,
            activation_callback_count: output_snapshot.map(|snapshot| snapshot.callback_count),
            elapsed_skip_frames,
            admission_target_frames,
            external_output_retirement_pending,
        })
    }

    fn reprime_prevalidated(
        &mut self,
        anchor: AudioSamplePosition,
        recovery_preroll: bool,
        renderer: Option<PreparedAudioPcmRenderer>,
        pcm_policy: PcmRetirementPolicy,
    ) -> Result<(), AudioPlaybackError> {
        // Output/device recovery cannot acquire a Runtime mutex on the caller
        // while its serial SourceClosed/earlier job may still own that mutex.
        // Keep the close gate, invalidate only its request, and retire PCM using
        // the original same-Source Suspend path. Public mutations are gated;
        // request has not published its slot yet and finish has taken it.
        let pcm_policy = if let Some(close) = &self.source_close_admission {
            close.cancellation.cancel();
            PcmRetirementPolicy::Suspend
        } else {
            pcm_policy
        };
        if matches!(pcm_policy, PcmRetirementPolicy::FreshContinuity)
            && let Some(candidate) = &renderer
            && let Err(error) = candidate.validate_fresh_entry(anchor)
        {
            self.handoff_retired_render_owners(
                VecDeque::new(),
                renderer.map(|renderer| renderer.owner),
            );
            return Err(error);
        }
        let previous_generation = self.generation;
        let previous_renderer_id =
            self.renderer.as_ref().map(|renderer| renderer.materialization_id);
        let previous_in_flight = self.in_flight;
        let suspended_retirement = matches!(pcm_policy, PcmRetirementPolicy::Suspend)
            .then_some(self.native_control_output_retirement)
            .flatten();
        // A control hold changes scheduling/output generation, never the actual
        // installed renderer/Runtime/object. Preserve its sole claim and binding
        // so the exact frame-clear retry can still address the same object.
        let preserve_native_owner = matches!(
            pcm_policy,
            PcmRetirementPolicy::BeginNativeHold | PcmRetirementPolicy::PreserveNativeHold
        ) || (matches!(pcm_policy, PcmRetirementPolicy::Suspend)
            && self.renderer.is_some());
        let same_renderer = matches!((&self.renderer, &renderer),
            (Some(before), Some(after)) if before.materialization_id == after.materialization_id
                && Arc::ptr_eq(&before.owner, &after.owner));
        if preserve_native_owner && !same_renderer {
            return Err(AudioOwnerInstallationError::WrongRegistration.into());
        }
        let preserved_installation_generation = if preserve_native_owner {
            self.owner_installation.current_claim()?.map(|claim| claim.generation())
        } else {
            None
        };
        let (verifier, reservation) = if preserve_native_owner {
            (None, None)
        } else {
            // Read the actual Runtime's current verifier, never a cached previous
            // registration on this Arc. This metadata callback is outside the short
            // installation guard; a same-Arc candidate may have replaced its Runtime.
            let preflight = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let verifier = match renderer.as_ref() {
                    Some(renderer) if renderer.native_owner_binding_supported => Some(
                        renderer
                            .owner
                            .owner_installation_verifier()
                            .ok_or(AudioOwnerInstallationError::WrongRegistration)?,
                    ),
                    _ => None,
                };
                let expected = self.owner_installation.current_claim()?;
                let reservation = match &verifier {
                    Some(verifier) => self
                        .owner_installation
                        .reserve_install(&verifier.registration(), expected.as_ref())?,
                    None => self.owner_installation.reserve_clear(expected.as_ref())?,
                };
                Ok::<_, AudioOwnerInstallationError>((verifier, reservation))
            }));
            let (verifier, reservation) = match preflight {
                Ok(Ok(preflight)) => preflight,
                Ok(Err(error)) => {
                    if let Some(renderer) = renderer {
                        self.handoff_retired_render_owners(VecDeque::new(), Some(renderer.owner));
                    }
                    return Err(error.into());
                }
                Err(payload) => {
                    dispose_canonical_or_abandon_opaque_panic_payload(payload);
                    if let Some(renderer) = renderer {
                        self.handoff_retired_render_owners(VecDeque::new(), Some(renderer.owner));
                    }
                    return Err(AudioPlaybackError::OwnerRegistrationPanicked);
                }
            };
            (verifier, Some(reservation))
        };
        let quiescence_token = match self.output.deactivate() {
            Ok(token) => token,
            Err(error) => {
                if let Some(renderer) = renderer {
                    self.handoff_retired_render_owners(VecDeque::new(), Some(renderer.owner));
                }
                return Err(error.into());
            }
        };
        // All foreign preflight finished. The actual slot exchange and claim
        // publication share only this short local guard, including clear swaps.
        // No native call, callback, owner drop or queue operation occurs inside it.
        let source = Arc::clone(&self.owner_installation);
        let installation = match reservation {
            Some(reservation) => match source.begin_commit(reservation) {
                Ok(installation) => Some(installation),
                Err(error) => {
                    if let Some(renderer) = renderer {
                        self.handoff_retired_render_owners(VecDeque::new(), Some(renderer.owner));
                    }
                    return Err(error.into());
                }
            },
            None => None,
        };
        self.generation_cancellation.cancel();
        if !preserve_native_owner {
            self.native_control_cancellation.cancel();
        }
        let retired_renderer = std::mem::replace(&mut self.renderer, renderer);
        if self.renderer.as_ref().map(|renderer| renderer.materialization_id)
            != previous_renderer_id
        {
            self.native_editor_attachment = None;
        }
        let installed_claim = installation.and_then(|installation| installation.commit());
        if !preserve_native_owner {
            self.native_owner_binding_status = None;
        }
        self.clear_output_pcm();
        let pending = if same_renderer {
            self.render_queue.take_pending_preserving_native_controls(
                previous_renderer_id,
                preserved_installation_generation,
                &self.owner_installation,
                pcm_policy,
            )
        } else {
            self.render_queue.take_pending()
        };
        let canceled_current = pending.iter().filter(|work|
            matches!(work, RenderWork::Pcm(work) if work.generation == previous_generation && Some(work.renderer_id) == previous_renderer_id)).count();
        self.canceled_render_count =
            self.canceled_render_count.saturating_add(pending.len() as u64);
        self.handoff_retired_render_owners(
            pending,
            retired_renderer.map(|renderer| renderer.owner),
        );
        self.generation_cancellation = ExecutionCancellationToken::new();
        if !preserve_native_owner {
            self.native_control_cancellation = ExecutionCancellationToken::new();
            if let Some(work) = self.native_author_state_entry_request.take() {
                self.handoff_retired_render_owners(
                    VecDeque::from([RenderWork::NativeAuthorHandoff(work)]),
                    None,
                );
            }
        }
        self.generation += 1;
        self.invalidate_native_reprepare_output_retirement();
        if let (Some(renderer), Some(claim), Some(verifier)) =
            (&self.renderer, installed_claim, verifier)
        {
            let work = RenderWork::NativeOwnerBindings(NativeOwnerBindingWork {
                generation: self.generation,
                renderer_id: renderer.materialization_id,
                renderer: Arc::clone(&renderer.owner),
                claim,
                verifier: verifier.clone(),
                cancellation: self.native_control_cancellation.clone(),
            });
            if let Err(work) = self.render_queue.push(work) {
                self.native_owner_binding_status =
                    Some(AudioPcmNativeOwnerBindingStatus::Unavailable(
                        AudioPcmNativeOwnerBindingRefusal::WorkerUnavailable,
                    ));
                self.handoff_retired_render_owners(VecDeque::from([work]), None);
            }
        }
        match pcm_policy {
            PcmRetirementPolicy::FreshContinuity => self.pcm_journal.begin(
                self.renderer.as_ref().map(|renderer| renderer.materialization_id),
                self.generation,
            ),
            PcmRetirementPolicy::BeginNativeHold => {
                match (
                    previous_renderer_id,
                    previous_in_flight.checked_sub(canceled_current),
                ) {
                    (Some(renderer_id), Some(outstanding)) => {
                        if self
                            .pcm_journal
                            .hold(
                                renderer_id,
                                previous_generation,
                                self.generation,
                                outstanding,
                            )
                            .is_err()
                        {
                            self.pcm_journal.begin(None, self.generation);
                        }
                    }
                    _ => self.pcm_journal.begin(None, self.generation),
                }
            }
            PcmRetirementPolicy::PreserveNativeHold => match self.renderer.as_ref() {
                Some(renderer) => self
                    .pcm_journal
                    .advance_pending_generation(renderer.materialization_id, self.generation),
                None => self.pcm_journal.begin(None, self.generation),
            },
            PcmRetirementPolicy::Suspend => {
                if self.native_control_hold.is_some() || suspended_retirement.is_some() {
                    match self.renderer.as_ref() {
                        Some(renderer) => self.pcm_journal.advance_pending_generation(
                            renderer.materialization_id,
                            self.generation,
                        ),
                        None => self.pcm_journal.begin(None, self.generation),
                    }
                } else {
                    self.pcm_journal.begin(
                        self.renderer.as_ref().map(|renderer| renderer.materialization_id),
                        self.generation,
                    );
                }
            }
        }
        self.generation_entry_pending = true;
        self.in_flight = 0;
        self.in_flight_frames = 0;
        self.next_start_sample = anchor.sample();
        self.generation_render_anchor = if matches!(pcm_policy, PcmRetirementPolicy::Suspend) {
            // No PCM generation was admitted at this transport coordinate.
            None
        } else {
            self.renderer.as_ref().map(|_| anchor)
        };
        self.media_anchor = None;
        self.quiescence_token = quiescence_token;
        if self.native_control_hold.is_some() || suspended_retirement.is_some() {
            self.native_control_output_retirement = Some(NativeControlOutputRetirement {
                generation: self.generation,
                token: quiescence_token,
                stream_generation: suspended_retirement
                    .and_then(|retirement| retirement.stream_generation)
                    .or_else(|| quiescence_token.map(|token| token.stream_generation)),
                media_anchor: suspended_retirement.and_then(|retirement| retirement.media_anchor),
                acknowledged: false,
            });
        }
        self.output_generation_ready = false;
        self.activation_preroll_satisfied = false;
        let underrun_frames =
            self.output.snapshot().map_or(0, |output| output.stream_underrun_frames);
        self.underrun_baseline_frames = underrun_frames;
        self.last_underrun_frames = underrun_frames;
        self.recovery_preroll = recovery_preroll;
        if matches!(pcm_policy, PcmRetirementPolicy::Suspend) {
            self.render_blocked = self.renderer.is_some();
            self.recovery_preroll = false;
        }
        Ok(())
    }

    fn validate_sample_anchor(
        &self,
        anchor: AudioSamplePosition,
    ) -> Result<(), AudioPlaybackError> {
        validate_audio_playback_anchor(anchor, self.config.sample_rate)
    }

    fn validate_output_contract(&self) -> Result<(), AudioPlaybackError> {
        let Some(snapshot) = self.output.snapshot() else {
            return Ok(());
        };
        if snapshot.contract.sample_rate != self.config.sample_rate {
            return Err(AudioPlaybackError::OutputSampleRateMismatch {
                expected: self.config.sample_rate,
                actual: snapshot.contract.sample_rate,
            });
        }
        let actual_layout = snapshot.contract.channel_layout;
        if actual_layout != self.config.channel_layout {
            return Err(AudioPlaybackError::OutputChannelLayoutMismatch {
                expected: self.config.channel_layout,
                actual: actual_layout,
            });
        }
        Ok(())
    }

    /// Current blocked native generation, independently of output-device availability.
    ///
    /// Fatal execution loss and explicit source replacement retire this identity.
    /// A missing physical output does not grant native DSP or clock continuation.
    pub fn native_control_hold_generation(&self) -> Option<u64> {
        (self.native_control_hold.is_some()
            && self.renderer.is_some()
            && self.snapshot(AudioPlaybackMode::Preroll).state
                != AudioPlaybackState::ExecutionUnavailable)
            .then_some(self.generation)
    }

    /// Current configuration generation, excluding editor lifecycle holds.
    pub fn native_reprepare_pending_generation(&self) -> Option<u64> {
        matches!(
            self.native_control_hold,
            Some(NativeControlHold::Reprepare { .. })
        )
        .then(|| self.native_control_hold_generation())
        .flatten()
    }

    fn invalidate_native_reprepare_output_retirement(&mut self) {
        if let Some(NativeControlHold::Reprepare { phase, .. }) = &mut self.native_control_hold {
            *phase = NativeRepreparePhase::WaitingOutput;
        }
    }

    /// Current exact cleanup target from the one held control state.
    pub fn native_editor_cleanup_target(&self) -> Option<mondrian_core::NativeAudioEditorTarget> {
        self.native_control_hold.and_then(NativeControlHold::cleanup_target)
    }

    /// Visit an original complete PCM suffix retained by this exact held renderer.
    ///
    /// The visitor borrows existing original windows without cloning/re-rendering.
    /// A range outside admitted coverage, stale renderer/generation, unsettled old
    /// work or wrong grid is an explicit refusal. This does not establish a DAC
    /// anchor, DSP checkpoint, PDC migration or permission to reactivate/resume.
    pub fn visit_native_retained_pcm(
        &self,
        pending_generation: u64,
        requested_start: AudioSamplePosition,
        visitor: impl FnMut(crate::AudioRetainedPcmWindow<'_>),
    ) -> Result<crate::AudioRetainedPcmEvidence, crate::AudioRetainedPcmError> {
        if self.native_control_hold_generation() != Some(pending_generation) {
            return Err(crate::AudioRetainedPcmError::StaleOwner);
        }
        let renderer = self.renderer.as_ref().ok_or(crate::AudioRetainedPcmError::StaleOwner)?;
        self.pcm_journal.visit(
            renderer.materialization_id,
            pending_generation,
            requested_start,
            visitor,
        )
    }

    /// Finalize the held restart anchor for the exact still-pending generation.
    ///
    /// Output retirement must already be acknowledged. This changes no native
    /// contract, renderer, PCM, generation, author state or pending admission.
    pub fn finalize_native_control_anchor(
        &mut self,
        pending_generation: u64,
        anchor: AudioSamplePosition,
    ) -> Result<bool, AudioPlaybackError> {
        if self.native_control_hold_generation() != Some(pending_generation)
            || !self.native_control_output_retirement.is_some_and(|retirement| {
                retirement.generation == pending_generation && retirement.acknowledged
            })
        {
            return Ok(false);
        }
        self.validate_sample_anchor(anchor)?;
        let reprepare_retired =
            if let Some(NativeControlHold::Reprepare { phase, .. }) = self.native_control_hold {
                let retirement = self.native_control_output_retirement.expect("checked retirement");
                if phase != NativeRepreparePhase::WaitingOutput
                    || retirement.token != self.quiescence_token
                    || (retirement.token.is_some() && !self.output_generation_ready)
                    || self.pcm_journal.old_work_unsettled()
                {
                    return Ok(false);
                }
                let renderer = self.renderer.as_ref().expect("checked held renderer");
                Some(NativeReprepareOutputRetired {
                    generation: retirement.generation,
                    renderer_id: renderer.materialization_id,
                    installed_generation: self
                        .owner_installation
                        .current_claim()?
                        .map(|claim| claim.generation()),
                    token: retirement.token,
                    stream_generation: retirement.stream_generation,
                    anchor,
                })
            } else {
                None
            };
        self.native_control_output_retirement = None;
        if let Some(retired) = reprepare_retired
            && let Some(NativeControlHold::Reprepare { phase, .. }) = &mut self.native_control_hold
        {
            *phase = NativeRepreparePhase::OutputRetired(retired);
        }
        self.next_start_sample = anchor.sample();
        if self.generation_render_anchor.is_some() {
            self.generation_render_anchor = self.renderer.as_ref().map(|_| anchor);
        }
        self.author_state_entry_output_retired(anchor);
        if let Some(NativeControlHold::EditorDetachedAwaitingQuiescence(target)) =
            self.native_control_hold
        {
            self.native_control_hold = Some(NativeControlHold::EditorCleanupCompletePaused(target));
        }
        Ok(true)
    }

    /// One cleanup admission for explicit native Close results and PCM preflight.
    /// The actual renderer/claim and original complete PCM journal are retained.
    fn begin_native_editor_cleanup_hold(
        &mut self,
        target: mondrian_core::NativeAudioEditorTarget,
        restart_anchor: AudioSamplePosition,
        start_sample: i64,
        events: &mut Vec<AudioPlaybackEvent>,
    ) -> Result<bool, AudioPlaybackError> {
        // Reprepare already owns PCM retirement. A partial editor close
        // must not replace its callback or start another output rotation.
        if self.has_retained_native_reprepare()
            || self.native_editor_cleanup_target() == Some(target)
        {
            return Ok(false);
        }
        let final_output = self.output.snapshot();
        let final_media_anchor = self.media_anchor;
        let previous_generation = self.generation;
        self.reprime_prevalidated(
            restart_anchor,
            false,
            self.renderer.clone(),
            PcmRetirementPolicy::BeginNativeHold,
        )?;
        self.native_control_hold = Some(NativeControlHold::EditorCleanupPending(target));
        self.native_control_output_retirement = Some(NativeControlOutputRetirement {
            generation: self.generation,
            token: self.quiescence_token,
            stream_generation: final_output.map(|snapshot| snapshot.stream_generation),
            media_anchor: final_media_anchor,
            acknowledged: false,
        });
        self.render_blocked = true;
        self.recovery_preroll = false;
        events.push(AudioPlaybackEvent::NativeEditorCleanupRequired {
            previous_generation,
            pending_generation: self.generation,
            start_sample,
            restart_anchor,
            final_output,
            final_media_anchor,
            target,
        });
        Ok(true)
    }

    fn publish_native_control_output_quiescence(&mut self, events: &mut Vec<AudioPlaybackEvent>) {
        let Some(retirement) = self.native_control_output_retirement else {
            return;
        };
        if retirement.generation != self.generation {
            self.native_control_output_retirement = None;
            return;
        }
        if retirement.acknowledged {
            if self.native_control_hold.is_none() {
                self.native_control_output_retirement = None;
            }
            return;
        }
        if self.pcm_journal.old_work_unsettled() {
            return;
        }
        if retirement.token != self.quiescence_token
            || (retirement.token.is_some() && !self.output_generation_ready)
        {
            return;
        }
        let final_output = self
            .output
            .snapshot()
            .filter(|snapshot| Some(snapshot.stream_generation) == retirement.stream_generation);
        // A real author Ack may finish the control before callback quiescence.
        // Retain its output obligation until this actual token/old-work witness.
        self.native_control_output_retirement = self
            .native_control_hold
            .map(|_| NativeControlOutputRetirement { acknowledged: true, ..retirement });
        match self.native_control_hold {
            Some(NativeControlHold::Reprepare { .. }) => {
                events.push(AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                    pending_generation: retirement.generation,
                    final_output,
                    final_media_anchor: retirement.media_anchor,
                })
            }
            Some(
                NativeControlHold::EditorCleanupPending(target)
                | NativeControlHold::EditorDetachedAwaitingQuiescence(target)
                | NativeControlHold::EditorCleanupCompletePaused(target),
            ) => events.push(AudioPlaybackEvent::NativeEditorCleanupOutputQuiesced {
                pending_generation: retirement.generation,
                target,
                final_output,
                final_media_anchor: retirement.media_anchor,
            }),
            Some(NativeControlHold::AuthorStateEntry {
                phase: AuthorStateEntryPhase::WaitingForOutput,
                ..
            }) => events.push(AudioPlaybackEvent::NativeAuthorStateEntryOutputQuiesced {
                pending_generation: retirement.generation,
                final_output,
                final_media_anchor: retirement.media_anchor,
            }),
            _ => {}
        }
    }

    fn clear_output_pcm(&mut self) {
        self.output.clear();
        self.output_discarded_frames = 0;
    }

    /// Poll lifecycle, completions, watermarks, and preroll without waiting on workers.
    pub fn poll(
        &mut self,
        mode: AudioPlaybackMode,
        authority: AudioSamplePosition,
    ) -> Result<AudioPlaybackPoll, AudioPlaybackError> {
        let mut events = Vec::new();
        if self.render_execution_unavailable || self.shutdown_requested {
            self.cancel_stale_native_parameter_query(&mut events);
            return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
        }
        if self.render_retirement_faulted.load(AtomicOrdering::Acquire) {
            if self.mark_render_execution_unavailable() {
                events.push(AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly {
                    reason: "render-owner retirement became unavailable".to_owned(),
                });
            }
            self.cancel_stale_native_parameter_query(&mut events);
            return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
        }
        if let Some(reason) = self.finished_render_worker_reason() {
            if self.mark_render_execution_unavailable() {
                events.push(AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly { reason });
            }
            self.cancel_stale_native_parameter_query(&mut events);
            return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
        }

        // This is the sole fallible part of a poll. It reserves every possible
        // generation rotation and the largest sample-cursor advance before an
        // output event, completion, queue entry, or callback state is consumed.
        let preflight = self.validate_poll_arithmetic(mode, authority)?;
        self.cancel_stale_native_parameter_query(&mut events);
        let mut elapsed_skip_frames = preflight.elapsed_skip_frames;
        let mut admission_target_frames = preflight.admission_target_frames;
        let mut generation_rotations = 0_u64;

        let should_poll_output =
            self.output.snapshot().is_some() || (mode.renders_pcm() && self.renderer.is_some());
        if should_poll_output {
            // Lifecycle work remains bounded and leaves later events queued for
            // the next independently preflighted poll.
            if let Some(event) = self.output.poll() {
                match event {
                    RealtimeAudioOutputEvent::Opened { stream_generation, evidence } => {
                        self.validate_output_contract()?;
                        let observed = self
                            .output
                            .snapshot()
                            .ok_or(RealtimeAudioOutputControlError::OutputUnavailable)?
                            .contract;
                        if evidence.contract != observed {
                            return Err(AudioPlaybackError::OutputNegotiationEvidenceMismatch {
                                selected: evidence.contract,
                                observed,
                            });
                        }
                        // The first physical stream attaches to an already
                        // requested transport entry. Stateful sources must
                        // render its prefix before the normal clock trim.
                        let start = if self.output_lifecycle.opened_count == 0
                            && mode.renders_pcm()
                            && self.renderer.as_ref().is_some_and(|renderer| {
                                renderer.continuity_model
                                    != AudioPcmContinuityModel::IndependentWindows
                            }) {
                            self.generation_render_anchor.unwrap_or(preflight.authority)
                        } else {
                            preflight.authority
                        };
                        self.latest_output_device_evidence = Some(evidence.clone());
                        self.output_lifecycle.opened_count =
                            self.output_lifecycle.opened_count.saturating_add(1);
                        self.output_lifecycle.last_opened_generation = Some(stream_generation);
                        self.stream_media_anchor = None;
                        self.consecutive_render_generation_failures = 0;
                        self.render_blocked = self.native_control_hold.is_some();
                        if self.native_control_hold.is_some() {
                            self.reprime_prevalidated(
                                preflight.authority,
                                false,
                                self.renderer.clone(),
                                PcmRetirementPolicy::PreserveNativeHold,
                            )?;
                        } else if mode == AudioPlaybackMode::AwaitingSource {
                            self.suspend_prevalidated(preflight.authority)?;
                        } else {
                            self.recover_prevalidated(start, false)?;
                        }
                        elapsed_skip_frames = Some(0);
                        admission_target_frames = self.config.high_watermark_frames;
                        generation_rotations += 1;
                        events
                            .push(AudioPlaybackEvent::DeviceOpened { stream_generation, evidence });
                    }
                    RealtimeAudioOutputEvent::Lost { reason, final_snapshot } => {
                        let final_media_anchor = self
                            .stream_media_anchor
                            .filter(|(stream_generation, _)| {
                                *stream_generation == final_snapshot.stream_generation
                            })
                            .map(|(_, anchor)| anchor);
                        self.stream_media_anchor = None;
                        self.output_lifecycle.lost_count =
                            self.output_lifecycle.lost_count.saturating_add(1);
                        match reason {
                            RealtimeAudioOutputLossReason::ControlledRecycle => {
                                self.output_lifecycle.controlled_recycle_count = self
                                    .output_lifecycle
                                    .controlled_recycle_count
                                    .saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::BackendFailure => {
                                self.output_lifecycle.backend_loss_count =
                                    self.output_lifecycle.backend_loss_count.saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::DeactivationFailed => {
                                self.output_lifecycle.deactivation_failed_count = self
                                    .output_lifecycle
                                    .deactivation_failed_count
                                    .saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::DefaultDeviceChanged => {
                                self.output_lifecycle.default_device_change_count = self
                                    .output_lifecycle
                                    .default_device_change_count
                                    .saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::DeviceSelectionChanged => {
                                self.output_lifecycle.device_selection_change_count = self
                                    .output_lifecycle
                                    .device_selection_change_count
                                    .saturating_add(1);
                            }
                        }
                        self.output_lifecycle.last_lost_generation =
                            Some(final_snapshot.stream_generation);
                        self.output_lifecycle.last_loss = Some(AudioOutputLossSnapshot {
                            reason,
                            final_output: final_snapshot,
                            final_media_anchor,
                        });
                        self.invalidate_generation_without_output(preflight.authority, true);
                        elapsed_skip_frames = None;
                        generation_rotations += 1;
                        events.push(AudioPlaybackEvent::DeviceLost {
                            reason,
                            final_output: final_snapshot,
                            final_media_anchor,
                        });
                    }
                    RealtimeAudioOutputEvent::OpenFailed { retry_after, failure } => {
                        events.push(AudioPlaybackEvent::DeviceOpenFailed { retry_after, failure });
                    }
                    RealtimeAudioOutputEvent::WorkerStartFailed { reason } => {
                        events.push(AudioPlaybackEvent::DeviceWorkerStartFailed { reason });
                    }
                    RealtimeAudioOutputEvent::WorkerStoppedUnexpectedly { reason } => {
                        self.stream_media_anchor = None;
                        self.invalidate_generation_without_output(preflight.authority, true);
                        elapsed_skip_frames = None;
                        generation_rotations += 1;
                        events.push(AudioPlaybackEvent::DeviceWorkerStoppedUnexpectedly { reason });
                    }
                }
            }
        }

        if preflight.external_output_retirement_pending && generation_rotations == 0 {
            // The device worker has closed callback admission but has not yet
            // published the frozen Lost snapshot. Its newer deactivation
            // revision invalidates this module's activation token. Leave PCM
            // and generation state untouched until that lifecycle fact arrives.
            return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
        }

        if let Some(token) = self.quiescence_token
            && !self.output_generation_ready
        {
            match self.output.is_quiescent(token) {
                Ok(true) => {
                    // The acknowledgement closes every callback block that could
                    // have observed the previous active revision. Clear once more
                    // before admitting any PCM for the new render generation.
                    self.clear_output_pcm();
                    self.output_generation_ready = true;
                }
                Ok(false) => {}
                Err(RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                    token_revision,
                    current_revision,
                }) if current_revision > token_revision => {
                    // The device owner has begun a newer deactivation while
                    // retiring this exact stream. The old token cannot admit
                    // PCM or reactivate the callback, but the frozen Lost
                    // event is published only after concrete stream drop.
                    // Keep the generation closed until that lifecycle event
                    // invalidates the old output on a later bounded poll.
                }
                Err(error) => return Err(error.into()),
            }
        }

        if self.drive_native_author_state_entry(
            preflight.authority,
            generation_rotations == 0,
            &mut events,
        )? {
            generation_rotations += 1;
        }

        self.publish_native_control_output_quiescence(&mut events);

        loop {
            let completion = match self.completion_rx.try_recv() {
                Ok(completion) => completion,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.mark_render_execution_unavailable() {
                        events.push(AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly {
                            reason: "render completion channel disconnected".to_owned(),
                        });
                    }
                    return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
                }
            };
            let completion = match completion {
                RenderCompletion::Pcm(completion) => completion,
                RenderCompletion::NativeReprepare(completion) => {
                    self.accept_native_reprepare_completion(completion, &mut events);
                    continue;
                }
                RenderCompletion::NativeAuthorTerminalBatch(completion) => {
                    self.accept_terminal_author_completion(completion, &mut events);
                    continue;
                }
                RenderCompletion::NativeAuthorHandoff(completion) => {
                    self.accept_native_author_handoff_completion(*completion, &mut events);
                    continue;
                }
                RenderCompletion::NativeParameterQuery(completion) => {
                    let NativeParameterQueryCompletion {
                        ticket,
                        generation,
                        renderer_id,
                        installed_generation,
                        cancellation,
                        query,
                        mut completion,
                    } = *completion;
                    if !self.native_parameter_query_pending.as_ref().is_some_and(|pending| {
                        (pending.ticket, pending.generation, pending.renderer_id)
                            == (ticket, generation, renderer_id)
                    }) {
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                        continue;
                    }
                    if cancellation.is_canceled() {
                        completion = AudioNativeParameterQueryCompletion::Cancelled;
                    }
                    let current = generation == self.generation
                        && self
                            .renderer
                            .as_ref()
                            .is_some_and(|renderer| renderer.materialization_id == renderer_id)
                        && self
                            .owner_installation
                            .current_claim()?
                            .is_some_and(|claim| claim.generation() == installed_generation)
                        && self.native_editor_attachment == Some((renderer_id, query.target));
                    self.native_parameter_query_pending = None;
                    if !current {
                        completion = AudioNativeParameterQueryCompletion::Cancelled;
                    }
                    events.push(AudioPlaybackEvent::NativeParameterQueryCompleted {
                        ticket,
                        renderer_id,
                        generation,
                        query,
                        completion,
                    });
                    continue;
                }
                RenderCompletion::NativeEditor(completion) => {
                    let NativeEditorCompletion {
                        renderer_id,
                        cancellation,
                        claim,
                        intent,
                        outcome,
                    } = *completion;
                    let current_claim = self.owner_installation.current_claim()?;
                    let current_install = current_claim
                        .as_ref()
                        .is_some_and(|current| current.generation() == claim.generation());
                    // A completed SDK effect still owns its exact view receipt
                    // across reinstallation of the same Runtime. Current binding
                    // checks still govern parameter and author operations.
                    let retained_effect = !matches!(
                        outcome,
                        mondrian_core::NativeAudioEditorControlOutcome::Refused(_)
                    ) && current_claim
                        .as_ref()
                        .is_some_and(|current| current.same_registration(&claim));
                    let same_renderer = self
                        .renderer
                        .as_ref()
                        .is_some_and(|renderer| renderer.materialization_id == renderer_id);
                    let retained_close = matches!(
                        intent,
                        mondrian_core::NativeAudioEditorControlIntent::Close { .. }
                    );
                    if same_renderer
                        && (((current_install || retained_close) && !cancellation.is_canceled())
                            || retained_effect)
                    {
                        match &outcome {
                            mondrian_core::NativeAudioEditorControlOutcome::Opened {
                                target,
                                ..
                            } => self.native_editor_attachment = Some((renderer_id, *target)),
                            mondrian_core::NativeAudioEditorControlOutcome::ClosePending {
                                target,
                                ..
                            } if self.native_editor_attachment.is_none_or(
                                |(owner, retained)| {
                                    owner == renderer_id
                                        && (retained == *target
                                            || Some(retained) == intent.expected_target())
                                },
                            ) =>
                            {
                                self.native_editor_attachment = Some((renderer_id, *target))
                            }
                            mondrian_core::NativeAudioEditorControlOutcome::Closed { target }
                                if self.native_editor_attachment.is_some_and(
                                    |(owner, retained)| {
                                        owner == renderer_id
                                            && (retained == *target
                                                || Some(retained) == intent.expected_target())
                                    },
                                ) =>
                            {
                                self.native_editor_attachment = None;
                            }
                            mondrian_core::NativeAudioEditorControlOutcome::Closed { .. }
                            | mondrian_core::NativeAudioEditorControlOutcome::ClosePending {
                                ..
                            } => {}
                            mondrian_core::NativeAudioEditorControlOutcome::Refused(_) => {}
                        }
                        if let mondrian_core::NativeAudioEditorControlOutcome::ClosePending {
                            target,
                            stage: mondrian_core::NativeAudioEditorDetachStage::ClearHostFrame,
                        } = &outcome
                            && self.begin_native_editor_cleanup_hold(
                                *target,
                                preflight.authority,
                                preflight.authority.sample(),
                                &mut events,
                            )?
                        {
                            elapsed_skip_frames = Some(0);
                            admission_target_frames = self.config.high_watermark_frames;
                            generation_rotations += 1;
                        }
                        if let mondrian_core::NativeAudioEditorControlOutcome::Closed { target } =
                            &outcome
                        {
                            if self.native_control_hold
                                == Some(NativeControlHold::EditorCleanupPending(*target))
                            {
                                self.native_control_hold =
                                    Some(if self.native_control_output_retirement.is_none() {
                                        NativeControlHold::EditorCleanupCompletePaused(*target)
                                    } else {
                                        NativeControlHold::EditorDetachedAwaitingQuiescence(*target)
                                    });
                            }
                            if self.native_control_hold
                                == Some(NativeControlHold::EditorCleanupCompletePaused(*target))
                            {
                                events.push(AudioPlaybackEvent::NativeEditorCleanupReadyPaused {
                                    pending_generation: self.generation,
                                    target: *target,
                                });
                            }
                        }
                        events.push(AudioPlaybackEvent::NativeEditorObserved {
                            renderer_id,
                            generation: self.generation,
                            intent,
                            outcome,
                        });
                    } else {
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                        // A refusal settles the original intent without
                        // transferring attachment or native owner authority.
                        if same_renderer
                            && matches!(
                                outcome,
                                mondrian_core::NativeAudioEditorControlOutcome::Refused(_)
                            )
                        {
                            events.push(AudioPlaybackEvent::NativeEditorObserved {
                                renderer_id,
                                generation: self.generation,
                                intent,
                                outcome,
                            });
                        }
                    }
                    continue;
                }
                RenderCompletion::NativeObservations {
                    generation,
                    renderer_id,
                    installation_generation,
                    result,
                } => {
                    let result = match result {
                        NativeObservationCompletion::SourceClosed(result) => {
                            self.accept_source_close_completion(
                                generation,
                                renderer_id,
                                installation_generation,
                                result,
                            );
                            continue;
                        }
                        result => result,
                    };
                    if self.native_diagnostic_in_flight == Some((generation, renderer_id)) {
                        self.native_diagnostic_in_flight = None;
                    }
                    if generation == self.generation
                        && self
                            .renderer
                            .as_ref()
                            .is_some_and(|renderer| renderer.materialization_id == renderer_id)
                        && self.owner_installation.current_claim().is_ok_and(|claim| {
                            claim.map(|claim| claim.generation()) == installation_generation
                        })
                    {
                        match result {
                            NativeObservationCompletion::Observed(Some(batch))
                                if !batch.is_empty_complete() =>
                            {
                                let batch = *batch;
                                if let Some(diagnostics) = batch.diagnostics
                                    && !diagnostics.is_empty_complete()
                                {
                                    events.push(AudioPlaybackEvent::NativeDiagnosticsObserved {
                                        renderer_id,
                                        generation,
                                        batch: Box::new(diagnostics),
                                    });
                                }
                                // Refresh actual view target before parameter/proposal
                                // admission on this same renderer/claim completion.
                                if let Some(observation) = batch.attachment {
                                    if !observation.retained
                                        && self.native_editor_attachment
                                            == Some((renderer_id, observation.previous))
                                    {
                                        self.native_editor_attachment = None;
                                    }
                                    events.push(
                                        AudioPlaybackEvent::NativeEditorAttachmentObserved {
                                            renderer_id,
                                            generation,
                                            observation: Box::new(observation),
                                        },
                                    );
                                }
                                if let Some(observation) = batch.parameters {
                                    events.push(
                                        AudioPlaybackEvent::NativeParameterObservationsObserved {
                                            renderer_id,
                                            generation,
                                            observation: Box::new(observation),
                                        },
                                    );
                                }
                                if let Some(proposal) = batch.author {
                                    events.push(AudioPlaybackEvent::NativeAuthorProposalObserved {
                                        renderer_id,
                                        generation,
                                        proposal: Box::new(proposal),
                                    });
                                }
                            }
                            NativeObservationCompletion::SourceClosed(result) => {
                                self.retire_source_close_result(result)
                            }
                            NativeObservationCompletion::Observed(_) => {}
                            NativeObservationCompletion::PortNames { locator, observation } => {
                                if let Some(source) = self.native_port_names_source() {
                                    let observation = observation.filter(|observed| {
                                        observed.target.installed_generation
                                            == source.installation_generation
                                            && locator.matches_target(observed.target)
                                    });
                                    events.push(AudioPlaybackEvent::NativePortNamesObserved {
                                        source,
                                        locator,
                                        observation,
                                    });
                                }
                            }
                            NativeObservationCompletion::Refused(reason) => {
                                events.push(AudioPlaybackEvent::NativeObservationPollRefused {
                                    renderer_id,
                                    generation,
                                    reason,
                                })
                            }
                        }
                    } else {
                        if let NativeObservationCompletion::Observed(Some(batch)) = result {
                            self.native_diagnostic_discarded_records = self
                                .native_diagnostic_discarded_records
                                .saturating_add(batch.diagnostic_record_count() as u64);
                        }
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                    }
                    continue;
                }
                RenderCompletion::NativeOwnerBindings {
                    generation,
                    renderer_id,
                    installation_generation,
                    status,
                } => {
                    // Binding belongs to the installed Source, independently
                    // of a PCM-only suspension/generation retirement.
                    if self
                        .renderer
                        .as_ref()
                        .is_some_and(|renderer| renderer.materialization_id == renderer_id)
                        && self.owner_installation.current_claim().is_ok_and(|claim| {
                            claim.is_some_and(|claim| claim.generation() == installation_generation)
                        })
                    {
                        self.native_owner_binding_status = Some(status);
                        events.push(AudioPlaybackEvent::NativeOwnerBindingsObserved {
                            renderer_id,
                            generation,
                            status,
                        });
                    } else {
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                    }
                    continue;
                }
            };
            if completion.generation != self.generation
                || self
                    .renderer
                    .as_ref()
                    .is_none_or(|renderer| renderer.materialization_id != completion.renderer_id)
            {
                if self
                    .pcm_journal
                    .expects_old_completion(completion.renderer_id, completion.generation)
                {
                    match completion.result {
                        RenderCompletionResult::DeferredForReprepare(_)
                        | RenderCompletionResult::DeferredForEditorCleanup(_)
                        | RenderCompletionResult::DeferredForNativeAuthor { .. } => {}
                        result => match validate_rendered_buffer(completion.request, result) {
                            Ok(buffer) => {
                                let _ = self.pcm_journal.record(
                                    completion.renderer_id,
                                    completion.generation,
                                    completion.request,
                                    buffer,
                                );
                            }
                            Err(_) => self.pcm_journal.invalidate_suffix(),
                        },
                    }
                    self.pcm_journal.settle_old_completion();
                }
                self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                continue;
            }
            self.in_flight = self.in_flight.saturating_sub(1);
            self.in_flight_frames =
                self.in_flight_frames.saturating_sub(completion.request.frame_count);
            let admission =
                if let RenderCompletionResult::DeferredForReprepare(notice) = &completion.result {
                    CompletionAdmission::DeferForReprepare(*notice)
                } else if let RenderCompletionResult::DeferredForEditorCleanup(target) =
                    &completion.result
                {
                    CompletionAdmission::DeferForEditorCleanup(*target)
                } else if let RenderCompletionResult::DeferredForNativeAuthor {
                    target,
                    entry_pending,
                } = &completion.result
                {
                    CompletionAdmission::DeferForNativeAuthor {
                        target: **target,
                        entry_pending: *entry_pending,
                    }
                } else if !self.output_generation_ready {
                    CompletionAdmission::InvalidateGeneration(
                        "current-generation PCM completed before callback quiescence".to_owned(),
                    )
                } else {
                    match validate_rendered_buffer(completion.request, completion.result) {
                        Ok(buffer) => {
                            let enqueued = self.output.enqueue(&buffer);
                            // Keep the actual complete owner even after the queue
                            // copy; only the bounded journal owns this PCM Vec now.
                            let _ = self.pcm_journal.record(
                                completion.renderer_id,
                                completion.generation,
                                completion.request,
                                buffer,
                            );
                            match enqueued {
                                Ok(()) => CompletionAdmission::Accepted,
                                Err(error) => CompletionAdmission::InvalidateGeneration(format!(
                                    "device output rejected complete PCM window: {error}"
                                )),
                            }
                        }
                        Err(reason) if completion.allow_window_silence => {
                            let silence = AudioBuffer::silent(
                                completion.request.sample_rate,
                                completion.request.channel_layout,
                                completion.request.frame_count,
                            );
                            match self.output.enqueue(&silence) {
                                Ok(()) => CompletionAdmission::SubstitutedWithSilence(reason),
                                Err(error) => CompletionAdmission::InvalidateGeneration(format!(
                            "render failed ({reason}); exact-silence output was rejected: {error}"
                        )),
                            }
                        }
                        Err(reason) => CompletionAdmission::InvalidateGeneration(reason),
                    }
                };
            match admission {
                CompletionAdmission::Accepted => {
                    if matches!(completion.request.continuity, AudioPcmContinuity::Enter(_)) {
                        self.generation_entry_pending = false;
                    }
                }
                CompletionAdmission::SubstitutedWithSilence(reason) => {
                    self.render_substitution_count =
                        self.render_substitution_count.saturating_add(1);
                    events.push(AudioPlaybackEvent::RenderSubstitutedWithSilence {
                        generation: completion.generation,
                        start_sample: completion.request.output_start_sample(),
                        reason,
                    });
                }
                CompletionAdmission::DeferForReprepare(notice) => {
                    let final_output = self.output.snapshot();
                    let final_media_anchor = self.media_anchor;
                    let previous_generation = completion.generation;
                    self.reprime_prevalidated(
                        preflight.authority,
                        false,
                        self.renderer.clone(),
                        PcmRetirementPolicy::BeginNativeHold,
                    )?;
                    self.native_control_hold = Some(NativeControlHold::Reprepare {
                        notice,
                        phase: NativeRepreparePhase::WaitingOutput,
                        admission: NativeReprepareAdmission::Unstarted,
                    });
                    self.native_control_output_retirement = Some(NativeControlOutputRetirement {
                        generation: self.generation,
                        token: self.quiescence_token,
                        stream_generation: final_output.map(|snapshot| snapshot.stream_generation),
                        media_anchor: final_media_anchor,
                        acknowledged: false,
                    });
                    self.render_blocked = true;
                    self.recovery_preroll = false;
                    elapsed_skip_frames = Some(0);
                    admission_target_frames = self.config.high_watermark_frames;
                    generation_rotations += 1;
                    events.push(AudioPlaybackEvent::NativeReprepareRequired {
                        previous_generation,
                        pending_generation: self.generation,
                        start_sample: completion.request.output_start_sample(),
                        restart_anchor: preflight.authority,
                        final_output,
                        final_media_anchor,
                        notice,
                    });
                }
                CompletionAdmission::DeferForNativeAuthor { target, entry_pending } => {
                    if matches!(completion.request.continuity, AudioPcmContinuity::Enter(_)) {
                        self.generation_entry_pending = entry_pending;
                    }
                    self.begin_native_author_hold(
                        target,
                        Some(completion.request.output_start_sample()),
                    );
                    events.push(AudioPlaybackEvent::NativeAuthorPending {
                        target,
                        start_sample: completion.request.output_start_sample(),
                        generation: self.generation,
                    });
                }
                CompletionAdmission::DeferForEditorCleanup(target) => {
                    if self.begin_native_editor_cleanup_hold(
                        target,
                        preflight.authority,
                        completion.request.output_start_sample(),
                        &mut events,
                    )? {
                        elapsed_skip_frames = Some(0);
                        admission_target_frames = self.config.high_watermark_frames;
                        generation_rotations += 1;
                    }
                }
                CompletionAdmission::InvalidateGeneration(reason) => {
                    let final_output = self.output.snapshot();
                    let final_media_anchor = self.media_anchor;
                    let failed_generation = completion.generation;
                    let failed_start_sample = completion.request.output_start_sample();
                    self.render_generation_recovery_count =
                        self.render_generation_recovery_count.saturating_add(1);
                    self.consecutive_render_generation_failures =
                        self.consecutive_render_generation_failures.saturating_add(1);
                    let disposition = if self.consecutive_render_generation_failures
                        >= self.config.max_consecutive_render_recoveries
                    {
                        self.suspend_prevalidated(preflight.authority)?;
                        AudioRenderRecoveryDisposition::Blocked
                    } else {
                        self.recover_prevalidated(preflight.authority, true)?
                    };
                    elapsed_skip_frames = Some(0);
                    admission_target_frames = self.config.high_watermark_frames;
                    generation_rotations += 1;
                    if disposition == AudioRenderRecoveryDisposition::Blocked {
                        self.render_blocked = true;
                        self.recovery_preroll = false;
                    }
                    events.push(AudioPlaybackEvent::RenderGenerationInvalidated {
                        failed_generation,
                        restart_generation: self.generation,
                        failed_start_sample,
                        restart_anchor: preflight.authority,
                        final_output,
                        final_media_anchor,
                        reason,
                        disposition,
                    });
                }
            }
        }

        if self.source_close_admission.is_some() {
            return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
        }

        if !mode.permits_consumption()
            && (self.output.snapshot().is_some_and(|snapshot| snapshot.active)
                || (!mode.renders_pcm() && (!self.generation_entry_pending || self.in_flight != 0)))
        {
            if !mode.renders_pcm() {
                self.suspend_prevalidated(preflight.authority)?;
            } else {
                self.recover_prevalidated(preflight.authority, true)?;
            }
            elapsed_skip_frames = Some(0);
            admission_target_frames = self.config.high_watermark_frames;
            generation_rotations += 1;
        }

        if !mode.renders_pcm() {
            if mode == AudioPlaybackMode::Idle && self.output_generation_ready {
                self.clear_output_pcm();
            }
            self.activation_preroll_satisfied = false;
            self.recovery_preroll = false;
            self.schedule_native_diagnostics(&mut events);
            return Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events });
        }

        let active_output = if mode.permits_consumption() {
            self.output.snapshot().filter(|output| output.active)
        } else {
            None
        };
        if let Some(output) = active_output
            && output.stream_underrun_frames > self.last_underrun_frames
        {
            let baseline = self.underrun_baseline_frames;
            let interval_total_frames = output.underrun_frames_since(baseline);
            // Round totals, never individual polls. The last fraction can
            // complete a recovery threshold without adding a new affected frame.
            let previous = output.missing_program_frames(self.last_underrun_frames - baseline);
            let delta_frames = interval_total_frames - previous;
            self.last_underrun_frames = output.stream_underrun_frames;
            if delta_frames > 0 {
                events.push(AudioPlaybackEvent::UnderrunObserved {
                    stream_generation: output.stream_generation,
                    delta_frames,
                    interval_total_frames,
                });
            }
            if output.underrun_reaches(baseline, self.config.underrun_recovery_threshold_frames)
                && !matches!(
                    self.native_control_hold,
                    Some(NativeControlHold::AuthorPending { .. })
                )
            {
                let final_media_anchor =
                    self.media_anchor.ok_or(AudioPlaybackError::ActiveOutputMissingMediaAnchor)?;
                events.push(AudioPlaybackEvent::UnderrunRecoveryStarted {
                    stream_generation: output.stream_generation,
                    missing_frames: interval_total_frames,
                    threshold_frames: self.config.underrun_recovery_threshold_frames,
                    final_output: output,
                    final_media_anchor,
                });
                self.underrun_recovery_count = self.underrun_recovery_count.saturating_add(1);
                debug_assert!(
                    generation_rotations < MAX_GENERATION_ROTATIONS_PER_POLL,
                    "poll generation-rotation bound must cover underrun recovery"
                );
                self.recover_prevalidated(preflight.authority, true)?;
                elapsed_skip_frames = Some(0);
                admission_target_frames = self.config.high_watermark_frames;
                generation_rotations += 1;
            }
        }

        if !self.render_blocked
            && self.output_generation_ready
            && let (Some(renderer), Some(output)) = (self.renderer.as_ref(), self.output.snapshot())
        {
            // Generation-owned DSP must acknowledge Enter before any Continue
            // can be admitted. Native control can defer Enter before it commits.
            let independent =
                renderer.continuity_model == AudioPcmContinuityModel::IndependentWindows;
            let activation_threshold =
                elapsed_skip_frames.and_then(|skip| skip.checked_add(self.config.preroll_frames));
            // Only free space above the activation reserve can wait for a
            // larger batch. Hidden preroll includes a discarded prefix and
            // the physical queue may clip the nominal high watermark.
            let headroom = admission_target_frames
                .saturating_sub(activation_threshold.unwrap_or(self.config.preroll_frames));
            while independent || !self.generation_entry_pending || self.in_flight == 0 {
                let capacity = self.available_pcm_frames(admission_target_frames);
                let (project_start, window, wraps) = match renderer.loop_range {
                    Some(range) => {
                        let segment = range.segment_at(self.next_start_sample);
                        let until_wrap =
                            usize::try_from(segment.frames_until_wrap).unwrap_or(usize::MAX);
                        let window = self.config.chunk_frames.min(until_wrap);
                        (segment.project_start, window, segment.starts_iteration)
                    }
                    None => (self.next_start_sample, self.config.chunk_frames, false),
                };
                // Loop startup fills through the last fragment, even before
                // the first callback. Never wait for a full window if that
                // would strand a valid queue below its activation threshold.
                let priming_loop = renderer.loop_range.is_some()
                    && (!output.active || output.active_callback_consumed_frames == 0);
                let frame_count = window.min(capacity);
                if frame_count == 0 || (!priming_loop && capacity < window.min(headroom)) {
                    break;
                }
                if self.generation_entry_pending
                    && renderer
                        .validate_fresh_entry(AudioSamplePosition::new(
                            self.next_start_sample,
                            preflight.authority.rate(),
                        ))
                        .is_err()
                {
                    // Native control completion can release a hold, but it
                    // cannot grant an unsupported Enter for this actual window.
                    self.render_blocked = true;
                    self.generation_render_anchor = None;
                    self.recovery_preroll = false;
                    break;
                }
                // The poll preflight proved this addition for every one of
                // the at-most `max_in_flight` admissions from either the
                // pre-poll cursor or any reprime anchor.
                let next_start_sample = self.next_start_sample + frame_count as i64;
                let generation = AudioPcmRenderGeneration::new(self.generation);
                let request = AudioPcmRenderRequest {
                    transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                    start_sample: project_start,
                    loop_position: renderer.loop_range.map(|range| AudioPcmLoopPosition {
                        range,
                        output_start_sample: self.next_start_sample,
                    }),
                    frame_count,
                    sample_rate: self.config.sample_rate,
                    channel_layout: self.config.channel_layout,
                    continuity: if self.generation_entry_pending {
                        AudioPcmContinuity::Enter(generation)
                    } else if wraps {
                        AudioPcmContinuity::Wrap(generation)
                    } else {
                        AudioPcmContinuity::Continue(generation)
                    },
                };
                let work = RenderWork::Pcm(PcmRenderWork {
                    generation: self.generation,
                    renderer_id: renderer.materialization_id,
                    request,
                    allow_window_silence: independent,
                    renderer: Arc::clone(&renderer.owner),
                    cancellation: self.generation_cancellation.clone(),
                });
                if self.render_queue.push(work).is_err() {
                    break;
                }
                if independent {
                    self.generation_entry_pending = false;
                }
                self.in_flight += 1;
                self.in_flight_frames += frame_count;
                self.next_start_sample = next_start_sample;
            }
            if !self.render_blocked
                && activation_threshold
                    .is_some_and(|required| self.output.buffered_frames() >= required)
            {
                self.activation_preroll_satisfied = true;
                self.consecutive_render_generation_failures = 0;
                if mode.permits_consumption()
                    && generation_rotations == 0
                    && let (Some(activation_authority), Some(observed_callback_count)) = (
                        preflight.activation_authority,
                        preflight.activation_callback_count,
                    )
                    && self.output.snapshot().is_some_and(|snapshot| !snapshot.active)
                {
                    let skip_frames =
                        elapsed_skip_frames.ok_or(AudioPlaybackError::CoordinateOverflow)?;
                    let token =
                        self.quiescence_token.ok_or(AudioPlaybackError::MissingQuiescenceToken)?;
                    let activation = RealtimeAudioOutputActivation {
                        observed_callback_count,
                        discarded_frames: self.output_discarded_frames,
                        discard_through: self
                            .output_discarded_frames
                            .checked_add(skip_frames)
                            .ok_or(AudioPlaybackError::CoordinateOverflow)?,
                    };
                    match self.output.activate_after_discard(token, activation) {
                        Ok(RealtimeAudioOutputActivationOutcome::Activated) => {
                            self.output_discarded_frames = activation.discard_through;
                            self.media_anchor = Some(activation_authority);
                            self.stream_media_anchor =
                                Some((token.stream_generation, activation_authority));
                            self.recovery_preroll = false;
                        }
                        Ok(RealtimeAudioOutputActivationOutcome::CallbackAdvanced {
                            discarded_frames,
                        }) => {
                            self.output_discarded_frames = discarded_frames;
                            self.activation_preroll_satisfied = false;
                        }
                        Err(RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                            token_revision,
                            current_revision,
                        }) if current_revision > token_revision => {
                            // Device retirement won the atomic control
                            // transition. No prefix was discarded and no
                            // activation occurred; wait for frozen Lost.
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }

        // PCM admission above has priority; diagnostics share its one bounded work queue.
        self.schedule_native_diagnostics(&mut events);
        debug_assert!(generation_rotations <= MAX_GENERATION_ROTATIONS_PER_POLL);
        Ok(AudioPlaybackPoll { snapshot: self.snapshot(mode), events })
    }

    fn available_pcm_frames(&self, admission_target_frames: usize) -> usize {
        if self.in_flight >= self.config.max_in_flight {
            return 0;
        }
        let Some(output_capacity) = output_capacity_frames(self.config.sample_rate) else {
            return 0;
        };
        admission_target_frames
            .min(output_capacity)
            .saturating_sub(self.output.buffered_frames())
            .saturating_sub(self.in_flight_frames)
    }

    fn finished_render_worker_reason(&mut self) -> Option<String> {
        let is_finished = self.render_worker.as_ref().is_some_and(JoinHandle::is_finished);
        if !is_finished {
            return None;
        }
        let Some(worker) = self.render_worker.take() else {
            return Some("render worker ownership was lost".to_owned());
        };
        Some(match self.join_render_worker(worker) {
            RenderWorkerJoinOutcome::Terminated => {
                "render worker exited without shutdown".to_owned()
            }
            RenderWorkerJoinOutcome::Panicked => "render worker panicked".to_owned(),
            RenderWorkerJoinOutcome::TerminalEvidenceMissing => {
                "render worker exited without supervisor terminal evidence".to_owned()
            }
            RenderWorkerJoinOutcome::CurrentThreadSkipped => {
                "render worker could not join itself".to_owned()
            }
        })
    }

    fn invalidate_generation_without_output(
        &mut self,
        authority: AudioSamplePosition,
        recovery_preroll: bool,
    ) {
        self.generation_cancellation.cancel();
        let pending = self.render_queue.take_pending_preserving_native_controls(
            self.renderer.as_ref().map(|renderer| renderer.materialization_id),
            self.owner_installation
                .current_claim()
                .ok()
                .flatten()
                .map(|claim| claim.generation()),
            &self.owner_installation,
            PcmRetirementPolicy::PreserveNativeHold,
        );
        self.canceled_render_count =
            self.canceled_render_count.saturating_add(pending.len() as u64);
        self.handoff_retired_render_owners(pending, None);
        self.generation_cancellation = ExecutionCancellationToken::new();
        self.generation += 1;
        self.invalidate_native_reprepare_output_retirement();
        if self.native_control_hold.is_some() {
            match self.renderer.as_ref() {
                Some(renderer) => self
                    .pcm_journal
                    .advance_pending_generation(renderer.materialization_id, self.generation),
                None => self.pcm_journal.begin(None, self.generation),
            }
        } else {
            self.pcm_journal.begin(
                self.renderer.as_ref().map(|renderer| renderer.materialization_id),
                self.generation,
            );
        }
        self.generation_entry_pending = true;
        self.in_flight = 0;
        self.in_flight_frames = 0;
        self.next_start_sample = authority.sample();
        self.generation_render_anchor = self.renderer.as_ref().map(|_| authority);
        self.output_discarded_frames = 0;
        self.media_anchor = None;
        self.quiescence_token = None;
        if self.native_control_hold.is_some() {
            self.native_control_output_retirement = Some(NativeControlOutputRetirement {
                generation: self.generation,
                token: None,
                stream_generation: None,
                media_anchor: None,
                acknowledged: false,
            });
        }
        self.output_generation_ready = false;
        self.activation_preroll_satisfied = false;
        self.underrun_baseline_frames = 0;
        self.last_underrun_frames = 0;
        self.recovery_preroll = recovery_preroll;
        if self.source_close_admission.is_some()
            || self
                .renderer
                .as_ref()
                .is_some_and(|renderer| renderer.validate_fresh_entry(authority).is_err())
        {
            self.render_blocked = true;
            self.generation_render_anchor = None;
            self.recovery_preroll = false;
        }
    }

    fn mark_render_execution_unavailable(&mut self) -> bool {
        if self.render_execution_unavailable {
            return false;
        }
        self.render_execution_unavailable = true;
        self.invalidate_native_reprepare_output_retirement();
        match self.output.deactivate() {
            Ok(token) => self.quiescence_token = token,
            Err(error) => {
                tracing::error!(%error, "failed closed while deactivating unavailable audio render execution");
                self.quiescence_token = None;
            }
        }
        self.output_generation_ready = false;
        self.generation_cancellation.cancel();
        self.native_control_cancellation.cancel();
        let pending = self.render_queue.stop();
        self.canceled_render_count =
            self.canceled_render_count.saturating_add(pending.len() as u64);
        if let Err(error) = self.owner_installation.revoke() {
            tracing::error!(%error, "native editor owner unavailable with closed audio execution");
        }
        let retired_renderer = self.renderer.take();
        self.handoff_retired_render_owners(
            pending,
            retired_renderer.map(|renderer| renderer.owner),
        );
        self.in_flight = 0;
        self.in_flight_frames = 0;
        self.generation_render_anchor = None;
        self.media_anchor = None;
        self.stream_media_anchor = None;
        self.activation_preroll_satisfied = false;
        self.recovery_preroll = false;
        true
    }

    /// Publish a latest-wins runtime output-device intent.
    ///
    /// A changed intent is observed by the device lifecycle worker and lowered
    /// through the same Lost/Open generation handoff as physical device loss.
    /// It does not mutate Project or Sequence state.
    pub fn set_output_device_selection(
        &self,
        selection: RealtimeAudioOutputDeviceSelection,
    ) -> bool {
        self.output.set_device_selection(selection)
    }

    /// Snapshot the machine-local output-device intent.
    pub fn output_device_selection(&self) -> RealtimeAudioOutputDeviceSelection {
        self.output.device_selection()
    }

    /// Most recent successful physical device/configuration negotiation.
    ///
    /// Evidence remains available after loss so diagnostics can explain which
    /// concrete contract preceded the synthetic-clock handoff.
    pub fn latest_output_device_evidence(&self) -> Option<&RealtimeAudioOutputDeviceEvidence> {
        self.latest_output_device_evidence.as_ref()
    }

    /// Return immutable state without advancing workers or lifecycle.
    pub fn snapshot(&self, mode: AudioPlaybackMode) -> AudioPlaybackSnapshot {
        let output = self.output.snapshot();
        let state = if self.render_execution_unavailable
            || self.shutdown_requested
            || self.render_retirement_unavailable()
            || self.render_worker.as_ref().is_none_or(JoinHandle::is_finished)
        {
            AudioPlaybackState::ExecutionUnavailable
        } else {
            match output {
                None => AudioPlaybackState::DeviceUnavailable,
                Some(_) if self.renderer.is_none() => AudioPlaybackState::WaitingForSource,
                Some(_)
                    if matches!(
                        self.native_control_hold,
                        Some(NativeControlHold::Reprepare { .. })
                    ) =>
                {
                    AudioPlaybackState::RepreparePending
                }
                Some(_)
                    if matches!(
                        self.native_control_hold,
                        Some(NativeControlHold::EditorCleanupCompletePaused(_))
                    ) =>
                {
                    AudioPlaybackState::EditorCleanupCompletePaused
                }
                Some(_)
                    if matches!(
                        self.native_control_hold,
                        Some(
                            NativeControlHold::AuthorPending { .. }
                                | NativeControlHold::AuthorStateEntry { .. }
                        )
                    ) =>
                {
                    AudioPlaybackState::NativeAuthorPending
                }
                Some(_) if self.native_control_hold.is_some() => {
                    AudioPlaybackState::EditorCleanupPending
                }
                Some(_) if !mode.renders_pcm() => AudioPlaybackState::Idle,
                Some(_) if self.render_blocked => AudioPlaybackState::RenderBlocked,
                Some(_) if self.recovery_preroll => AudioPlaybackState::Recovering,
                Some(snapshot) if snapshot.active => AudioPlaybackState::Active,
                Some(_) => AudioPlaybackState::Prerolling,
            }
        };
        AudioPlaybackSnapshot {
            generation: self.generation,
            in_flight: self.in_flight,
            next_start_sample: self.next_start_sample,
            media_anchor: self.media_anchor,
            activation_preroll_satisfied: self.activation_preroll_satisfied,
            state,
            output,
            render_substitution_count: self.render_substitution_count,
            render_generation_recovery_count: self.render_generation_recovery_count,
            stale_completion_count: self.stale_completion_count,
            canceled_render_count: self.canceled_render_count,
            active_interval_underrun_frames: output.map_or(0, |output| {
                output.underrun_frames_since(self.underrun_baseline_frames)
            }),
            underrun_recovery_count: self.underrun_recovery_count,
            output_lifecycle: self.output_lifecycle,
        }
    }
}

impl Drop for AudioPlayback {
    fn drop(&mut self) {
        let render_worker_detached = self.stop_render_worker_without_waiting();
        self.retire_pending_render_completions();
        self.flush_shutdown_pending_render_work();
        let retirement_worker_detached = self.stop_render_retirement_worker_without_waiting();
        if let Some(output) = self.output.take() {
            handoff_ordinary_audio_owner(output);
        }
        if let Some(renderer) = self.renderer.take() {
            handoff_ordinary_audio_owner(renderer.owner);
        }
        if self.render_worker_panics > 0 {
            tracing::error!("Audio Playback render worker panicked during shutdown");
        }
        if self.render_current_thread_detachments > 0 {
            tracing::error!("Audio Playback render worker could not synchronously join itself");
        }
        if render_worker_detached {
            tracing::warn!(
                "Audio Playback render worker was still running and detached during ordinary drop"
            );
        }
        if self.render_retirement_worker_panics > 0 {
            tracing::error!("Audio Playback render-owner retirement worker panicked");
        }
        if retirement_worker_detached {
            tracing::warn!(
                "Audio Playback render-owner retirement worker was still running and detached during ordinary drop"
            );
        }
    }
}

fn validate_config(config: AudioPlaybackConfig) -> Result<(), AudioPlaybackConfigError> {
    if config.sample_rate == 0
        || config.chunk_frames == 0
        || config.preroll_frames == 0
        || config.high_watermark_frames == 0
        || config.max_in_flight == 0
        || config.underrun_recovery_threshold_frames == 0
        || config.max_consecutive_render_recoveries == 0
    {
        return Err(AudioPlaybackConfigError::ZeroValue);
    }
    if config.preroll_frames > config.high_watermark_frames {
        return Err(AudioPlaybackConfigError::PrerollExceedsHighWatermark);
    }
    if config.max_in_flight >= MAX_RETIRED_RENDER_OWNERS - MAX_PENDING_NATIVE_WORK {
        return Err(AudioPlaybackConfigError::ExceedsRetirementCapacity);
    }
    let output_capacity_frames = output_capacity_frames(config.sample_rate)
        .ok_or(AudioPlaybackConfigError::ExceedsOutputCapacity)?;
    if config.chunk_frames > output_capacity_frames
        || config.high_watermark_frames > output_capacity_frames
    {
        return Err(AudioPlaybackConfigError::ExceedsOutputCapacity);
    }
    Ok(())
}

pub(crate) fn output_capacity_frames(sample_rate: u32) -> Option<usize> {
    usize::try_from(sample_rate)
        .ok()
        .and_then(|sample_rate| sample_rate.checked_mul(2))
}

fn validate_rendered_buffer(
    request: AudioPcmRenderRequest,
    result: RenderCompletionResult,
) -> Result<AudioBuffer, String> {
    let buffer = match result {
        RenderCompletionResult::Rendered(buffer) => buffer,
        RenderCompletionResult::Failed(reason) => return Err(reason),
        RenderCompletionResult::DeferredForReprepare(_)
        | RenderCompletionResult::DeferredForEditorCleanup(_)
        | RenderCompletionResult::DeferredForNativeAuthor { .. } => {
            return Err("native control outcome requires typed admission".to_owned());
        }
    };
    if buffer.sample_rate != request.sample_rate {
        return Err(format!(
            "rendered sample rate {} does not match requested {}",
            buffer.sample_rate, request.sample_rate
        ));
    }
    if buffer.channel_layout != request.channel_layout {
        return Err(format!(
            "rendered layout {} does not match requested {} layout",
            buffer.channel_layout, request.channel_layout,
        ));
    }
    let expected_samples = request
        .frame_count
        .checked_mul(request.channel_layout.channel_count())
        .ok_or_else(|| "requested PCM sample count overflowed".to_owned())?;
    if buffer.samples.len() != expected_samples {
        return Err(format!(
            "rendered interleaved sample count {} does not match exact requested {}",
            buffer.samples.len(),
            expected_samples,
        ));
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests;
