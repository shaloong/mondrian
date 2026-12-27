//! 音频缓冲区与混合器

use crate::audio_device::{
    prepare_realtime_audio_output, PreparedRealtimeAudioOutputBackend, RealtimeAudioOutputContract,
    RealtimeAudioOutputDeviceEvidence, RealtimeAudioOutputDeviceSelection,
    RealtimeAudioOutputOpenFailure, RealtimeAudioOutputOpenFailureCode,
};
use crossbeam_queue::ArrayQueue;
#[cfg(test)]
use mondrian_core::MondrianError;
use mondrian_core::{AudioChannelLayout, Result};
use output_rate_converter::OutputSampleRateConverter;
use parking_lot::Mutex;
#[cfg(test)]
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;

#[cfg(target_os = "macos")]
mod coreaudio_output;
mod cpal_output;
#[cfg(target_os = "linux")]
mod linux_alsa_output;
mod output_rate_converter;
#[cfg(target_os = "windows")]
mod windows_wasapi_output;

enum RealtimeAudioOutputStream {
    #[cfg(target_os = "macos")]
    MacCoreAudioNamed {
        _stream: coreaudio_output::NamedStream,
    },
    Cpal {
        _stream: cpal::Stream,
    },
    #[cfg(target_os = "linux")]
    LinuxAlsaNamed {
        _stream: linux_alsa_output::LinuxAlsaNamedOutputStream,
    },
    #[cfg(target_os = "windows")]
    WindowsWasapiNamed {
        _stream: windows_wasapi_output::WindowsWasapiNamedOutputStream,
    },
}

/// Prove that the selected physical output can create and start the exact
/// production stream contract, then close that same bounded owner.
pub fn probe_realtime_audio_output_contract(
    selection: &RealtimeAudioOutputDeviceSelection,
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
) -> std::result::Result<RealtimeAudioOutputDeviceEvidence, RealtimeAudioOutputOpenFailure> {
    let (output, handle, observer) =
        RealtimeAudioOutput::try_new(selection, sample_rate, channel_layout)
            .map_err(|error| error.into_open_failure(sample_rate, channel_layout))?;
    let evidence = output.device_evidence.as_ref().clone();
    drop(observer);
    drop(handle);
    drop(output);
    Ok(evidence)
}

// Native timestamps name the first frame; callback counters name the end.
fn callback_tail_playback_delay(
    first_frame_delay: Duration,
    frames: usize,
    sample_rate: u32,
) -> Result<Duration, mondrian_core::AudioTimeError> {
    use mondrian_core::AudioTimeError;
    if sample_rate == 0 {
        return Err(AudioTimeError::ZeroSampleRate);
    }
    let rate = u128::from(sample_rate);
    let frames = frames as u128;
    let seconds = u64::try_from(frames / rate).map_err(|_| AudioTimeError::PositionOverflow)?;
    let nanos = u64::try_from(((frames % rate) * 1_000_000_000).div_ceil(rate))
        .map_err(|_| AudioTimeError::PositionOverflow)?;
    Duration::from_secs(seconds)
        .checked_add(Duration::from_nanos(nanos))
        .and_then(|span| first_frame_delay.checked_add(span))
        .ok_or(AudioTimeError::PositionOverflow)
}

/// 原始 PCM 音频缓冲区（f32 交错格式）
#[derive(Debug, Clone)]
pub struct AudioBuffer {
    /// 交错 PCM f32 样本 [L0, R0, L1, R1, ...]
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    /// Semantic layout and canonical interleaving order.
    pub channel_layout: AudioChannelLayout,
}

impl AudioBuffer {
    pub fn silent(sample_rate: u32, channel_layout: AudioChannelLayout, frames: usize) -> Self {
        Self {
            samples: vec![0.0; frames * channel_layout.channel_count()],
            sample_rate,
            channel_layout,
        }
    }

    /// Channel count derived from the buffer's sole semantic layout authority.
    pub const fn channel_count(&self) -> usize {
        self.channel_layout.channel_count()
    }

    /// 帧数（样本数 / 声道数）
    pub fn frame_count(&self) -> usize {
        self.samples.len() / self.channel_count()
    }

    /// 时长（秒）
    pub fn duration_secs(&self) -> f64 {
        self.frame_count() as f64 / self.sample_rate as f64
    }

    /// 就地增益调整（线性乘数）
    pub fn apply_gain(&mut self, gain: f32) {
        for s in &mut self.samples {
            *s *= gain;
        }
    }

    /// 混合另一个缓冲区（加法混合，无响度归一化）
    pub fn mix_from(&mut self, other: &Self, gain: f32) {
        let len = self.samples.len().min(other.samples.len());
        for i in 0..len {
            self.samples[i] += other.samples[i] * gain;
        }
    }

    pub fn slice_frames(&self, start_frame: usize, frame_count: usize) -> Self {
        let channels = self.channel_count();
        let total_frames = self.frame_count();
        if start_frame >= total_frames || frame_count == 0 {
            return Self::silent(self.sample_rate, self.channel_layout, 0);
        }

        let end_frame = (start_frame + frame_count).min(total_frames);
        let start = start_frame * channels;
        let end = end_frame * channels;

        Self {
            samples: self.samples[start..end].to_vec(),
            sample_rate: self.sample_rate,
            channel_layout: self.channel_layout,
        }
    }
}

pub(crate) struct RealtimeAudioOutput {
    contract: RealtimeAudioOutputContract,
    device_evidence: Arc<RealtimeAudioOutputDeviceEvidence>,
    queue: Arc<ArrayQueue<f32>>,
    callback_control: Arc<RealtimeAudioCallbackControl>,
    activation_elapsed_ns: Arc<AtomicU64>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    snapshot_cache: Arc<Mutex<Option<RealtimeAudioOutputSnapshot>>>,
    stream_sample_rate: u32,
    _stream: RealtimeAudioOutputStream,
}

/// Sendable control/observation handle for a stream owned by its device thread.
pub(crate) struct RealtimeAudioOutputHandle {
    contract: RealtimeAudioOutputContract,
    device_evidence: Arc<RealtimeAudioOutputDeviceEvidence>,
    queue: Arc<ArrayQueue<f32>>,
    callback_control: Arc<RealtimeAudioCallbackControl>,
    activation_elapsed_ns: Arc<AtomicU64>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    snapshot_cache: Arc<Mutex<Option<RealtimeAudioOutputSnapshot>>>,
    stream_sample_rate: u32,
    logical_capacity_frames: usize,
    rate_converter: Option<OutputSampleRateConverter>,
}

/// Cloneable read-only evidence handle retained by the device worker after
/// the concrete physical stream is destroyed.
pub(crate) struct RealtimeAudioOutputObserver {
    contract: RealtimeAudioOutputContract,
    queue: Arc<ArrayQueue<f32>>,
    callback_control: Arc<RealtimeAudioCallbackControl>,
    activation_elapsed_ns: Arc<AtomicU64>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    snapshot_cache: Arc<Mutex<Option<RealtimeAudioOutputSnapshot>>>,
    stream_sample_rate: u32,
}

/// Identity of one callback-quiescence obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeAudioOutputQuiescenceToken {
    pub(crate) stream_generation: u64,
    pub(crate) revision: u64,
}

impl RealtimeAudioOutputQuiescenceToken {
    /// Issue one opaque obligation from the owning output adapter's stream/revision.
    ///
    /// The adapter must use a nonzero stream identity and must not reuse a revision
    /// for distinct outstanding obligations. Construction is not acknowledgement:
    /// only the owning adapter can prove that all old software callbacks completed.
    /// This token provides no physical DAC-drain proof.
    pub const fn new(stream_generation: u64, revision: u64) -> Self {
        Self { stream_generation, revision }
    }

    /// Concrete stream identity whose callbacks are being retired.
    pub const fn stream_generation(self) -> u64 {
        self.stream_generation
    }

    /// Owning adapter's exact callback-control revision.
    pub const fn revision(self) -> u64 {
        self.revision
    }
}

/// Prefix and callback evidence for one attempt to activate a quiescent stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeAudioOutputActivation {
    /// Most recent completed callback used to predict the next audible sample.
    pub observed_callback_count: u64,
    /// Frames already removed from this generation's staged prefix.
    pub discarded_frames: usize,
    /// Total frames to remove from the generation origin before consumption.
    pub discard_through: usize,
}

/// Outcome at the single queue/first-callback boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeAudioOutputActivationOutcome {
    /// The next callback may consume from the selected queue head.
    Activated,
    /// A newer callback took the boundary. Retry using this exact queue head.
    CallbackAdvanced {
        /// Total prefix already removed, including any trim during this attempt.
        discarded_frames: usize,
    },
}

/// Checked failures at the realtime output control/queue boundary.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeAudioOutputControlError {
    /// No concrete output stream is currently installed.
    #[error("no concrete realtime output stream is available")]
    OutputUnavailable,
    /// A callback deactivation revision could not advance without reuse.
    #[error("callback quiescence revision exhausted for stream {stream_generation}")]
    QuiescenceRevisionExhausted { stream_generation: u64 },
    /// A quiescence token belongs to a different concrete stream.
    #[error(
        "callback quiescence token stream {token_generation} does not match current stream {current_generation}"
    )]
    StreamGenerationMismatch {
        token_generation: u64,
        current_generation: u64,
    },
    /// A stale token cannot activate a newer callback-control revision.
    #[error("callback quiescence token revision {token_revision} is stale; current revision is {current_revision}")]
    QuiescenceRevisionMismatch {
        token_revision: u64,
        current_revision: u64,
    },
    /// Activation was attempted before every active callback block completed.
    #[error("callback quiescence revision {revision} has not been confirmed")]
    CallbackNotQuiescent { revision: u64 },
    /// An activation request addressed an active callback interval.
    #[error("cannot activate a realtime output stream that is already active")]
    AlreadyActive,
    /// A frame-to-interleaved-sample calculation overflowed.
    #[error("realtime output interleaved sample coordinate overflow")]
    SampleCoordinateOverflow,
    /// Exact prefix discard requested more complete frames than are queued.
    #[error("cannot discard {requested_frames} PCM frames from {buffered_frames} buffered frames")]
    InsufficientBufferedFrames {
        requested_frames: usize,
        buffered_frames: usize,
    },
}

/// Rejection of one complete interleaved PCM buffer at the device queue seam.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RealtimeAudioOutputEnqueueError {
    /// No concrete output stream is bound to the Manager.
    #[error("no concrete realtime audio output stream is available")]
    OutputUnavailable,
    /// Buffer rate differs from the concrete stream rate.
    #[error("PCM sample rate {actual} does not match output rate {expected}")]
    SampleRateMismatch { expected: u32, actual: u32 },
    /// Buffer semantic layout differs from the concrete stream layout.
    #[error("PCM layout {actual} does not match output layout {expected}")]
    ChannelLayoutMismatch {
        expected: AudioChannelLayout,
        actual: AudioChannelLayout,
    },
    /// Interleaved samples do not form complete frames in the declared layout.
    #[error("PCM sample count {samples} is not divisible by {channels} channels")]
    IncompleteInterleavedFrame { samples: usize, channels: usize },
    /// Stateful output-rate conversion failed before any converted sample was queued.
    #[error("PCM output sample-rate conversion failed: {detail}")]
    SampleRateConversionFailed { detail: String },
    /// The whole buffer cannot fit; no sample was admitted.
    #[error("PCM output queue has {available_samples} samples free but needs {required_samples}")]
    InsufficientCapacity {
        required_samples: usize,
        available_samples: usize,
    },
    /// Queue length exceeded its fixed capacity, violating the queue contract.
    #[error("PCM output queue length exceeded its fixed capacity")]
    InvalidQueueOccupancy,
}

/// Failure to construct one concrete realtime output generation.
#[derive(Debug, Error)]
pub(crate) enum RealtimeAudioOutputCreateError {
    /// Every non-zero stream-generation identity has already been issued.
    #[error("realtime audio stream generation identity space is exhausted")]
    StreamGenerationExhausted,
    /// Concrete device negotiation or stream creation failed.
    #[error(transparent)]
    Open(#[from] RealtimeAudioOutputOpenFailure),
}

impl RealtimeAudioOutputCreateError {
    pub(crate) fn into_open_failure(
        self,
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
    ) -> RealtimeAudioOutputOpenFailure {
        match self {
            Self::StreamGenerationExhausted => RealtimeAudioOutputOpenFailure::before_selection(
                RealtimeAudioOutputOpenFailureCode::StreamGenerationExhausted,
                sample_rate,
                channel_layout,
                crate::RealtimeAudioCandidateCounts::default(),
                "every non-zero realtime stream generation has already been issued",
            ),
            Self::Open(failure) => failure,
        }
    }
}

/// Callback-derived audio output evidence. This is not an exact hardware playhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeAudioOutputSnapshot {
    /// Exact process-monotonic instant at which this immutable snapshot was
    /// captured. Consumers must bind callback age and active duration to this
    /// instant rather than to a later queue-processing time.
    pub captured_at: Instant,
    /// Concrete physical output stream generation.
    pub stream_generation: u64,
    /// Exact device contract selected from the current candidate enumeration.
    pub contract: RealtimeAudioOutputContract,
    /// Frames requested by callbacks since stream creation.
    pub callback_consumed_frames: u64,
    /// Callback-consumed frames since the output was most recently activated.
    pub active_callback_consumed_frames: u64,
    /// Monotonic wall time since the current consumption interval began.
    pub active_duration: Option<Duration>,
    /// Number of output callbacks observed.
    pub callback_count: u64,
    /// Frames submitted as silence while playback was disabled, since stream creation.
    /// Expressed at the negotiated contract sample rate, like the consumption counters.
    pub inactive_callback_frames: u64,
    /// Actual callback rate, which can differ from the Program contract.
    pub stream_sample_rate: u32,
    /// Missing active PCM since stream creation, in physical callback frames.
    pub stream_underrun_frames: u64,
    /// Frame count requested by the latest callback.
    pub last_callback_frames: u32,
    /// Predicted delay until the endpoint of the latest callback reaches the
    /// device. Native first-frame timestamps include the callback's frame span
    /// here so this delay and the consumed-frame counter name the same point.
    pub last_callback_playback_delay: Option<Duration>,
    /// Bound attached to the latest playback-delay observation. Native device
    /// clocks publish query/quantization uncertainty; portable callbacks retain
    /// their complete callback span.
    pub last_callback_playback_delay_uncertainty: Option<Duration>,
    /// Device position in nanoseconds minus its correlated host clock time.
    /// Only differences within one stream generation have meaning.
    pub last_callback_clock_offset_ns: Option<i64>,
    /// Runtime age of the latest callback, or `None` before the first callback.
    pub last_callback_age: Option<Duration>,
    /// PCM frames currently waiting in the output queue.
    pub buffered_frames: usize,
    /// Whether the physical output Adapter reported an asynchronous stream error.
    pub stream_failed: bool,
    /// Whether playback consumption is currently enabled.
    pub active: bool,
}

impl RealtimeAudioOutputSnapshot {
    /// Program frames affected by missing PCM, rounded up once per stream.
    pub fn underrun_frames(&self) -> u64 {
        self.underrun_frames_since(0)
    }

    /// Subtract in device units first. A fractional frame from a retired
    /// interval must never hide the first loss after reactivation.
    pub(crate) fn underrun_frames_since(&self, stream_baseline: u64) -> u64 {
        self.missing_program_frames(self.stream_underrun_frames.saturating_sub(stream_baseline))
    }

    pub(crate) fn missing_program_frames(&self, stream_frames: u64) -> u64 {
        scale_frames_ceil_u64(
            stream_frames,
            self.stream_sample_rate,
            self.contract.sample_rate,
        )
    }

    /// A partial Program frame is observable but cannot trigger early recovery.
    pub(crate) fn underrun_reaches(&self, stream_baseline: u64, threshold: u64) -> bool {
        scale_frames_floor_u64(
            self.stream_underrun_frames.saturating_sub(stream_baseline),
            self.stream_sample_rate,
            self.contract.sample_rate,
        ) >= threshold
    }
}

struct RealtimeAudioOutputTelemetry {
    stream_generation: u64,
    origin: Instant,
    snapshot_update_in_progress: AtomicBool,
    snapshot_revision: AtomicU64,
    callback_consumed_frames: AtomicU64,
    active_callback_consumed_frames: AtomicU64,
    callback_count: AtomicU64,
    inactive_callback_frames: AtomicU64,
    underrun_frames: AtomicU64,
    last_callback_frames: AtomicU64,
    last_callback_playback_delay_ns: AtomicU64,
    last_callback_playback_delay_uncertainty_ns: AtomicU64,
    last_callback_clock_offset_ns: AtomicI64,
    last_callback_clock_offset_available: AtomicBool,
    last_callback_elapsed_ns: AtomicU64,
    stream_failed: AtomicBool,
}

struct RealtimeAudioCallbackControl {
    control_transition: Mutex<()>,
    snapshot_update_in_progress: AtomicBool,
    snapshot_revision: AtomicU64,
    // The upper bits count arrivals, including callbacks that emit silence.
    // Admission and activation order against the same word, so the queue
    // cannot be made active for a callback that already chose silence.
    callback_entry: AtomicU64,
    deactivation_revision: AtomicU64,
    confirmed_quiescence_revision: AtomicU64,
}

impl RealtimeAudioCallbackControl {
    const ACTIVE: u64 = 1;
    const CLAIMED: u64 = 2;
    const ENTRY_INCREMENT: u64 = 4;

    fn is_active(&self) -> bool {
        self.callback_entry.load(Ordering::Acquire) & Self::ACTIVE != 0
    }

    fn new() -> Self {
        Self {
            control_transition: Mutex::new(()),
            snapshot_update_in_progress: AtomicBool::new(false),
            snapshot_revision: AtomicU64::new(0),
            callback_entry: AtomicU64::new(0),
            deactivation_revision: AtomicU64::new(0),
            confirmed_quiescence_revision: AtomicU64::new(0),
        }
    }

    fn request_deactivation(
        &self,
        stream_generation: u64,
        telemetry: &RealtimeAudioOutputTelemetry,
    ) -> std::result::Result<RealtimeAudioOutputQuiescenceToken, RealtimeAudioOutputControlError>
    {
        let _transition = self.control_transition.lock();
        let revision = if self.is_active() {
            let previous = match self.deactivation_revision.fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |current| current.checked_add(1),
            ) {
                Ok(previous) => previous,
                Err(_) => {
                    // Identity exhaustion cannot permit further PCM
                    // consumption even though no reusable token can be issued.
                    self.callback_entry.fetch_and(!Self::ACTIVE, Ordering::AcqRel);
                    return Err(
                        RealtimeAudioOutputControlError::QuiescenceRevisionExhausted {
                            stream_generation,
                        },
                    );
                }
            };
            let revision = previous + 1;
            if !self.begin_snapshot_update(telemetry) {
                self.callback_entry.fetch_and(!Self::ACTIVE, Ordering::AcqRel);
                self.confirm_if_quiescent();
                return Ok(RealtimeAudioOutputQuiescenceToken { stream_generation, revision });
            }
            self.callback_entry.fetch_and(!Self::ACTIVE, Ordering::AcqRel);
            self.finish_snapshot_update();
            revision
        } else {
            self.deactivation_revision.load(Ordering::Acquire)
        };
        self.confirm_if_quiescent();
        Ok(RealtimeAudioOutputQuiescenceToken { stream_generation, revision })
    }

    fn validate_deactivation(
        &self,
        stream_generation: u64,
    ) -> std::result::Result<(), RealtimeAudioOutputControlError> {
        let _transition = self.control_transition.lock();
        if self.is_active() && self.deactivation_revision.load(Ordering::Acquire) == u64::MAX {
            Err(RealtimeAudioOutputControlError::QuiescenceRevisionExhausted { stream_generation })
        } else {
            Ok(())
        }
    }

    fn begin_callback_block(&self, telemetry: &RealtimeAudioOutputTelemetry) -> bool {
        // Output callbacks for a stream are serialized. Claim an active block
        // in the same transition that takes the callback boundary. Deactivation
        // can then close admission while acknowledging this exact block only
        // after it has finished consuming the old queue.
        let entry =
            self.callback_entry.fetch_update(Ordering::AcqRel, Ordering::Acquire, |entry| {
                if entry & Self::CLAIMED != 0 {
                    return None;
                }
                let claim = if entry & Self::ACTIVE != 0 {
                    Self::CLAIMED
                } else {
                    0
                };
                entry.checked_add(Self::ENTRY_INCREMENT).map(|next| next | claim)
            });
        match entry {
            Ok(previous) => previous & Self::ACTIVE != 0,
            Err(_) => {
                telemetry.stream_failed.store(true, Ordering::Release);
                false
            }
        }
    }

    fn finish_callback_block(
        &self,
        consumed_active_pcm: bool,
        telemetry: &RealtimeAudioOutputTelemetry,
    ) {
        if consumed_active_pcm
            && self.callback_entry.fetch_and(!Self::CLAIMED, Ordering::AcqRel) & Self::CLAIMED == 0
        {
            telemetry.stream_failed.store(true, Ordering::Release);
        }
        self.confirm_if_quiescent();
    }

    fn confirm_if_quiescent(&self) {
        // An idle observation can acknowledge only a revision sampled before
        // it. A later deactivation may already own another active block.
        let requested = self.deactivation_revision.load(Ordering::Acquire);
        if self.callback_entry.load(Ordering::Acquire) & (Self::ACTIVE | Self::CLAIMED) == 0 {
            self.confirmed_quiescence_revision.fetch_max(requested, Ordering::AcqRel);
        }
    }

    fn is_quiescent(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
        stream_generation: u64,
    ) -> std::result::Result<bool, RealtimeAudioOutputControlError> {
        validate_quiescence_token(token, stream_generation, self)?;
        Ok(self.confirmed_quiescence_revision.load(Ordering::Acquire) >= token.revision)
    }

    fn activate_with_preparation(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
        activation: RealtimeAudioOutputActivation,
        telemetry: &RealtimeAudioOutputTelemetry,
        activation_elapsed_ns: &AtomicU64,
        prepare: impl FnOnce() -> std::result::Result<(), RealtimeAudioOutputControlError>,
    ) -> std::result::Result<RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputControlError>
    {
        use RealtimeAudioOutputActivationOutcome::{Activated, CallbackAdvanced};

        let stream_generation = telemetry.stream_generation;
        let _transition = self.control_transition.lock();
        validate_quiescence_token(token, stream_generation, self)?;
        if self.confirmed_quiescence_revision.load(Ordering::Acquire) < token.revision {
            return Err(RealtimeAudioOutputControlError::CallbackNotQuiescent {
                revision: token.revision,
            });
        }
        let entry = self.callback_entry.load(Ordering::Acquire);
        if entry & (Self::ACTIVE | Self::CLAIMED) != 0 {
            return Err(RealtimeAudioOutputControlError::AlreadyActive);
        }
        if entry / Self::ENTRY_INCREMENT != activation.observed_callback_count {
            return Ok(CallbackAdvanced { discarded_frames: activation.discarded_frames });
        }
        if !self.begin_snapshot_update(telemetry) {
            return Err(
                RealtimeAudioOutputControlError::QuiescenceRevisionExhausted { stream_generation },
            );
        }
        if let Err(error) = prepare() {
            self.finish_snapshot_update();
            return Err(error);
        }
        // Any callback that raced this reset was inactive and cannot change
        // these interval counters. Restore them if its entry beat our CAS.
        let previous_consumed = telemetry.active_callback_consumed_frames.swap(0, Ordering::AcqRel);
        let elapsed_ns = telemetry.origin.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let previous_activation = activation_elapsed_ns.swap(elapsed_ns, Ordering::AcqRel);
        let outcome = if self
            .callback_entry
            .compare_exchange(
                entry,
                entry | Self::ACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            Activated
        } else {
            telemetry
                .active_callback_consumed_frames
                .store(previous_consumed, Ordering::Release);
            activation_elapsed_ns.store(previous_activation, Ordering::Release);
            CallbackAdvanced { discarded_frames: activation.discard_through }
        };
        self.finish_snapshot_update();
        Ok(outcome)
    }

    fn begin_snapshot_update(&self, telemetry: &RealtimeAudioOutputTelemetry) -> bool {
        if self.snapshot_revision.load(Ordering::Acquire) == u64::MAX
            || self
                .snapshot_update_in_progress
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            telemetry.stream_failed.store(true, Ordering::Release);
            return false;
        }
        true
    }

    fn finish_snapshot_update(&self) {
        let advanced = self
            .snapshot_revision
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(1)
            })
            .is_ok();
        debug_assert!(advanced, "snapshot revision was preflighted");
        self.snapshot_update_in_progress.store(false, Ordering::Release);
    }
}

fn validate_quiescence_token(
    token: RealtimeAudioOutputQuiescenceToken,
    stream_generation: u64,
    control: &RealtimeAudioCallbackControl,
) -> std::result::Result<(), RealtimeAudioOutputControlError> {
    if token.stream_generation != stream_generation {
        return Err(RealtimeAudioOutputControlError::StreamGenerationMismatch {
            token_generation: token.stream_generation,
            current_generation: stream_generation,
        });
    }
    let current_revision = control.deactivation_revision.load(Ordering::Acquire);
    if token.revision != current_revision {
        return Err(
            RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                token_revision: token.revision,
                current_revision,
            },
        );
    }
    Ok(())
}

fn allocate_stream_generation(
    last_issued: &AtomicU64,
) -> std::result::Result<u64, RealtimeAudioOutputCreateError> {
    last_issued
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_add(1)
        })
        .map(|previous| previous + 1)
        .map_err(|_| RealtimeAudioOutputCreateError::StreamGenerationExhausted)
}

impl RealtimeAudioOutputTelemetry {
    fn new() -> std::result::Result<Self, RealtimeAudioOutputCreateError> {
        static LAST_STREAM_GENERATION: AtomicU64 = AtomicU64::new(0);
        Ok(Self {
            stream_generation: allocate_stream_generation(&LAST_STREAM_GENERATION)?,
            origin: Instant::now(),
            snapshot_update_in_progress: AtomicBool::new(false),
            snapshot_revision: AtomicU64::new(0),
            callback_consumed_frames: AtomicU64::new(0),
            active_callback_consumed_frames: AtomicU64::new(0),
            callback_count: AtomicU64::new(0),
            inactive_callback_frames: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            last_callback_frames: AtomicU64::new(0),
            last_callback_playback_delay_ns: AtomicU64::new(0),
            last_callback_playback_delay_uncertainty_ns: AtomicU64::new(0),
            last_callback_clock_offset_ns: AtomicI64::new(0),
            last_callback_clock_offset_available: AtomicBool::new(false),
            last_callback_elapsed_ns: AtomicU64::new(0),
            stream_failed: AtomicBool::new(false),
        })
    }

    // Bind the tail-delay estimate to the instant at which its source was sampled.
    // Buffer filling and sample conversion must not shift that clock origin.
    fn record_callback(
        &self,
        observed_at: Instant,
        active_block: bool,
        frames: usize,
        underrun_frames: usize,
        playback_delay: Duration,
        playback_delay_uncertainty: Duration,
        clock_offset_ns: Option<i64>,
    ) {
        // Every physical Adapter serializes callbacks for one stream. The checked writer flag
        // makes that contract observable and lets readers reject a torn set of
        // independently atomic callback facts without ever locking this path.
        if self.snapshot_revision.load(Ordering::Acquire) == u64::MAX
            || self
                .snapshot_update_in_progress
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            self.stream_failed.store(true, Ordering::Release);
            return;
        }
        let frames = match u64::try_from(frames) {
            Ok(frames) => frames,
            Err(_) => {
                self.stream_failed.store(true, Ordering::Release);
                u64::MAX
            }
        };
        let underrun_frames = u64::try_from(underrun_frames).unwrap_or(u64::MAX);
        saturating_atomic_add(&self.callback_consumed_frames, frames);
        saturating_atomic_add(&self.callback_count, 1);
        saturating_atomic_add(&self.underrun_frames, underrun_frames);
        self.last_callback_frames.store(frames, Ordering::Relaxed);
        if active_block {
            if self
                .active_callback_consumed_frames
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    current.checked_add(frames)
                })
                .is_err()
            {
                self.stream_failed.store(true, Ordering::Release);
            }
        } else {
            saturating_atomic_add(&self.inactive_callback_frames, frames);
        }
        self.last_callback_playback_delay_ns.store(
            playback_delay.as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        self.last_callback_playback_delay_uncertainty_ns.store(
            playback_delay_uncertainty.as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        self.last_callback_clock_offset_ns
            .store(clock_offset_ns.unwrap_or_default(), Ordering::Relaxed);
        self.last_callback_clock_offset_available
            .store(clock_offset_ns.is_some(), Ordering::Relaxed);
        let elapsed_ns =
            observed_at.duration_since(self.origin).as_nanos().min(u64::MAX as u128) as u64;
        self.last_callback_elapsed_ns.store(elapsed_ns, Ordering::Release);
        let advanced = self
            .snapshot_revision
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(1)
            })
            .is_ok();
        if !advanced {
            self.stream_failed.store(true, Ordering::Release);
        }
        self.snapshot_update_in_progress.store(false, Ordering::Release);
    }
}

fn saturating_atomic_add(value: &AtomicU64, increment: u64) {
    let _ = value.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(increment))
    });
}

impl RealtimeAudioOutput {
    pub(crate) fn try_new(
        selection: &RealtimeAudioOutputDeviceSelection,
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
    ) -> std::result::Result<
        (Self, RealtimeAudioOutputHandle, RealtimeAudioOutputObserver),
        RealtimeAudioOutputCreateError,
    > {
        let prepared = prepare_realtime_audio_output(selection, sample_rate, channel_layout)?;
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        let mut prepared = prepared;
        let contract = prepared.evidence.contract;
        #[cfg(target_os = "windows")]
        let mut contract = contract;
        let channels = contract.channels();

        let logical_capacity_frames = usize::try_from(sample_rate)
            .ok()
            .and_then(|rate| rate.checked_mul(2))
            .ok_or_else(|| {
                RealtimeAudioOutputOpenFailure::after_selection(
                    RealtimeAudioOutputOpenFailureCode::QueueCapacityOverflow,
                    contract,
                    "two-second logical PCM queue extent overflowed addressable memory",
                )
            })?;
        const MAX_NEGOTIATED_STREAM_RATE: usize = 192_000;
        let maximum_stream_rate = usize::try_from(sample_rate)
            .ok()
            .map(|rate| rate.max(MAX_NEGOTIATED_STREAM_RATE))
            .ok_or_else(|| {
                RealtimeAudioOutputOpenFailure::after_selection(
                    RealtimeAudioOutputOpenFailureCode::QueueCapacityOverflow,
                    contract,
                    "physical PCM queue rate exceeded addressable memory",
                )
            })?;
        let queue_capacity = maximum_stream_rate
            .checked_mul(usize::from(channels))
            .and_then(|samples_per_second| samples_per_second.checked_mul(2))
            .ok_or_else(|| {
                RealtimeAudioOutputOpenFailure::after_selection(
                    RealtimeAudioOutputOpenFailureCode::QueueCapacityOverflow,
                    contract,
                    "two-second realtime PCM queue extent overflowed addressable memory",
                )
            })?;
        let queue = Arc::new(ArrayQueue::new(queue_capacity));
        let callback_control = Arc::new(RealtimeAudioCallbackControl::new());
        let telemetry = Arc::new(RealtimeAudioOutputTelemetry::new().map_err(
            |error| match error {
                RealtimeAudioOutputCreateError::StreamGenerationExhausted => {
                    RealtimeAudioOutputOpenFailure::after_selection(
                        RealtimeAudioOutputOpenFailureCode::StreamGenerationExhausted,
                        contract,
                        "every non-zero realtime stream generation has already been issued",
                    )
                }
                RealtimeAudioOutputCreateError::Open(failure) => failure,
            },
        )?);
        let (stream, stream_sample_rate) = match prepared.backend {
            #[cfg(target_os = "macos")]
            PreparedRealtimeAudioOutputBackend::MacCoreAudioNamed { uid } => {
                let rate = prepared.evidence.stream_sample_rate;
                let (stream, frames) = coreaudio_output::NamedStream::start(
                    &uid,
                    contract,
                    rate,
                    Arc::clone(&queue),
                    Arc::clone(&callback_control),
                    Arc::clone(&telemetry),
                )?;
                prepared.evidence.buffer_frames = Some(frames);
                (
                    RealtimeAudioOutputStream::MacCoreAudioNamed { _stream: stream },
                    rate,
                )
            }
            PreparedRealtimeAudioOutputBackend::Cpal { device, config, sample_format } => {
                let stream = cpal_output::build_and_start(
                    &device,
                    &config,
                    sample_format,
                    Arc::clone(&queue),
                    Arc::clone(&callback_control),
                    Arc::clone(&telemetry),
                    contract,
                )?;
                (
                    RealtimeAudioOutputStream::Cpal { _stream: stream },
                    config.sample_rate,
                )
            }
            #[cfg(target_os = "linux")]
            PreparedRealtimeAudioOutputBackend::LinuxAlsaNamed { pcm_name } => {
                let (stream, buffer_frames) = linux_alsa_output::LinuxAlsaNamedOutputStream::start(
                    &pcm_name,
                    contract,
                    prepared.evidence.stream_sample_rate,
                    Arc::clone(&queue),
                    Arc::clone(&callback_control),
                    Arc::clone(&telemetry),
                )?;
                prepared.evidence.buffer_frames = Some(buffer_frames);
                (
                    RealtimeAudioOutputStream::LinuxAlsaNamed { _stream: stream },
                    prepared.evidence.stream_sample_rate,
                )
            }
            #[cfg(target_os = "windows")]
            PreparedRealtimeAudioOutputBackend::WindowsWasapiNamed {
                endpoint_id,
                channel_mask,
                access_policy,
            } => {
                let (stream, negotiation) =
                    windows_wasapi_output::WindowsWasapiNamedOutputStream::start(
                        endpoint_id,
                        contract.sample_rate,
                        usize::from(contract.channels()),
                        channel_mask,
                        access_policy,
                        Arc::clone(&queue),
                        Arc::clone(&callback_control),
                        Arc::clone(&telemetry),
                    )
                    .map_err(|error| {
                        let (start_failed, detail) = error.into_stage_and_detail();
                        RealtimeAudioOutputOpenFailure::after_selection(
                            if start_failed {
                                RealtimeAudioOutputOpenFailureCode::StreamStartFailed
                            } else {
                                RealtimeAudioOutputOpenFailureCode::StreamBuildFailed
                            },
                            contract,
                            detail,
                        )
                    })?;
                contract.sample_format = negotiation.sample_format;
                prepared.evidence.contract = contract;
                prepared.evidence.share_mode = negotiation.share_mode;
                prepared.evidence.exclusive_fallback_reason = negotiation.exclusive_fallback_reason;
                prepared.evidence.stream_container_bits = Some(negotiation.container_bits);
                prepared.evidence.stream_valid_bits = Some(negotiation.valid_bits);
                prepared.evidence.stream_sample_rate = negotiation.sample_rate;
                prepared.evidence.buffer_frames = Some(negotiation.buffer_frames);
                prepared.evidence.period_100ns = Some(negotiation.period_100ns);
                (
                    RealtimeAudioOutputStream::WindowsWasapiNamed { _stream: stream },
                    negotiation.sample_rate,
                )
            }
        };

        let rate_converter = (stream_sample_rate != contract.sample_rate)
            .then(|| {
                OutputSampleRateConverter::new(
                    contract.sample_rate,
                    stream_sample_rate,
                    usize::from(channels),
                )
            })
            .transpose()
            .map_err(|detail| {
                RealtimeAudioOutputOpenFailure::after_selection(
                    RealtimeAudioOutputOpenFailureCode::StreamBuildFailed,
                    contract,
                    detail,
                )
            })?;
        let snapshot_cache = Arc::new(Mutex::new(None));
        let device_evidence = Arc::new(prepared.evidence);
        let output = Self {
            contract,
            device_evidence,
            queue,
            callback_control,
            activation_elapsed_ns: Arc::new(AtomicU64::new(0)),
            telemetry,
            snapshot_cache,
            stream_sample_rate,
            _stream: stream,
        };
        let handle = RealtimeAudioOutputHandle {
            contract,
            device_evidence: Arc::clone(&output.device_evidence),
            queue: Arc::clone(&output.queue),
            callback_control: Arc::clone(&output.callback_control),
            activation_elapsed_ns: Arc::clone(&output.activation_elapsed_ns),
            telemetry: Arc::clone(&output.telemetry),
            snapshot_cache: Arc::clone(&output.snapshot_cache),
            stream_sample_rate,
            logical_capacity_frames,
            rate_converter,
        };
        let observer = RealtimeAudioOutputObserver {
            contract,
            queue: Arc::clone(&output.queue),
            callback_control: Arc::clone(&output.callback_control),
            activation_elapsed_ns: Arc::clone(&output.activation_elapsed_ns),
            telemetry: Arc::clone(&output.telemetry),
            snapshot_cache: Arc::clone(&output.snapshot_cache),
            stream_sample_rate,
        };
        Ok((output, handle, observer))
    }

    pub(crate) fn deactivate(
        &self,
    ) -> std::result::Result<RealtimeAudioOutputQuiescenceToken, RealtimeAudioOutputControlError>
    {
        self.callback_control
            .request_deactivation(self.telemetry.stream_generation, &self.telemetry)
    }

    pub(crate) fn force_inactive_for_retirement(&self) {
        let _transition = self.callback_control.control_transition.lock();
        let snapshot_update = self.callback_control.begin_snapshot_update(&self.telemetry);
        self.callback_control
            .callback_entry
            .fetch_and(!RealtimeAudioCallbackControl::ACTIVE, Ordering::AcqRel);
        self.telemetry.stream_failed.store(true, Ordering::Release);
        if snapshot_update {
            self.callback_control.finish_snapshot_update();
        }
        self.callback_control.confirm_if_quiescent();
    }

    /// Capture callback-consumption and health evidence without touching the platform stream.
    pub(crate) fn snapshot(&self) -> RealtimeAudioOutputSnapshot {
        capture_output_snapshot(
            self.contract,
            self.stream_sample_rate,
            &self.queue,
            &self.callback_control,
            &self.activation_elapsed_ns,
            &self.telemetry,
            &self.snapshot_cache,
        )
    }
}

impl RealtimeAudioOutputHandle {
    pub(crate) fn enqueue(
        &mut self,
        buffer: &AudioBuffer,
    ) -> std::result::Result<(), RealtimeAudioOutputEnqueueError> {
        if buffer.sample_rate != self.contract.sample_rate {
            return Err(RealtimeAudioOutputEnqueueError::SampleRateMismatch {
                expected: self.contract.sample_rate,
                actual: buffer.sample_rate,
            });
        }
        if buffer.channel_layout != self.contract.channel_layout {
            return Err(RealtimeAudioOutputEnqueueError::ChannelLayoutMismatch {
                expected: self.contract.channel_layout,
                actual: buffer.channel_layout,
            });
        }
        let channels = self.contract.channel_layout.channel_count();
        if !buffer.samples.len().is_multiple_of(channels) {
            return Err(
                RealtimeAudioOutputEnqueueError::IncompleteInterleavedFrame {
                    samples: buffer.samples.len(),
                    channels,
                },
            );
        }
        let available_samples = self
            .queue
            .capacity()
            .checked_sub(self.queue.len())
            .ok_or(RealtimeAudioOutputEnqueueError::InvalidQueueOccupancy)?;
        let samples = if let Some(converter) = self.rate_converter.as_mut() {
            let maximum_samples =
                converter.maximum_output_samples(buffer.samples.len()).map_err(|detail| {
                    RealtimeAudioOutputEnqueueError::SampleRateConversionFailed { detail }
                })?;
            if maximum_samples > available_samples {
                return Err(RealtimeAudioOutputEnqueueError::InsufficientCapacity {
                    required_samples: maximum_samples,
                    available_samples,
                });
            }
            converter.process(&buffer.samples).map_err(|detail| {
                RealtimeAudioOutputEnqueueError::SampleRateConversionFailed { detail }
            })?
        } else {
            &buffer.samples
        };
        if samples.len() > available_samples {
            return Err(RealtimeAudioOutputEnqueueError::InsufficientCapacity {
                required_samples: samples.len(),
                available_samples,
            });
        }
        // This handle is deliberately non-Clone and owned by the Manager, so
        // it is the queue's sole producer. The device callback only pops. Once
        // the whole-buffer capacity preflight succeeds, every push is proven to
        // succeed and the interleaved buffer is admitted atomically.
        for sample in samples {
            assert!(
                self.queue.push(*sample).is_ok(),
                "single-producer PCM capacity proof was violated"
            );
        }
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        while self.queue.pop().is_some() {}
        if let Some(converter) = self.rate_converter.as_mut() {
            converter.reset();
        }
    }

    pub(crate) fn deactivate(
        &self,
    ) -> std::result::Result<RealtimeAudioOutputQuiescenceToken, RealtimeAudioOutputControlError>
    {
        self.callback_control
            .request_deactivation(self.telemetry.stream_generation, &self.telemetry)
    }

    pub(crate) fn validate_deactivation(&self) -> Result<(), RealtimeAudioOutputControlError> {
        self.callback_control.validate_deactivation(self.telemetry.stream_generation)
    }

    pub(crate) fn is_quiescent(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
    ) -> std::result::Result<bool, RealtimeAudioOutputControlError> {
        self.callback_control.is_quiescent(token, self.telemetry.stream_generation)
    }

    #[cfg(test)]
    pub(crate) fn activate(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
    ) -> std::result::Result<(), RealtimeAudioOutputControlError> {
        let activation = RealtimeAudioOutputActivation {
            observed_callback_count: self.callback_control.callback_entry.load(Ordering::Acquire)
                / RealtimeAudioCallbackControl::ENTRY_INCREMENT,
            discarded_frames: 0,
            discard_through: 0,
        };
        assert_eq!(
            self.activate_after_discard(token, activation)?,
            RealtimeAudioOutputActivationOutcome::Activated
        );
        Ok(())
    }

    pub(crate) fn activate_after_discard(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
        activation: RealtimeAudioOutputActivation,
    ) -> std::result::Result<RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputControlError>
    {
        self.callback_control.activate_with_preparation(
            token,
            activation,
            &self.telemetry,
            &self.activation_elapsed_ns,
            || self.discard_frames(activation.discarded_frames, activation.discard_through),
        )
    }

    fn discard_frames(
        &self,
        discarded_frames: usize,
        discard_through: usize,
    ) -> std::result::Result<(), RealtimeAudioOutputControlError> {
        let channels = self.contract.channel_layout.channel_count();
        let scale = |frames| {
            scale_frames_ceil_usize(frames, self.contract.sample_rate, self.stream_sample_rate)
                .ok_or(RealtimeAudioOutputControlError::SampleCoordinateOverflow)
        };
        let frames = discard_through
            .checked_sub(discarded_frames)
            .ok_or(RealtimeAudioOutputControlError::SampleCoordinateOverflow)?;
        // Round the cumulative buffer positions once. Retrying a partial trim
        // otherwise adds a rounding error at every attempt on resampled output.
        let physical_frames = scale(discard_through)? - scale(discarded_frames)?;
        let requested_samples = physical_frames
            .checked_mul(channels)
            .ok_or(RealtimeAudioOutputControlError::SampleCoordinateOverflow)?;
        let buffered_samples = self.queue.len();
        if requested_samples > buffered_samples {
            return Err(
                RealtimeAudioOutputControlError::InsufficientBufferedFrames {
                    requested_frames: frames,
                    buffered_frames: scale_frames_floor_usize(
                        buffered_samples / channels,
                        self.stream_sample_rate,
                        self.contract.sample_rate,
                    ),
                },
            );
        }
        for _ in 0..requested_samples {
            if self.queue.pop().is_none() {
                return Err(
                    RealtimeAudioOutputControlError::InsufficientBufferedFrames {
                        requested_frames: frames,
                        buffered_frames: scale_frames_floor_usize(
                            self.queue.len() / channels,
                            self.stream_sample_rate,
                            self.contract.sample_rate,
                        ),
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) fn capacity_frames(&self) -> usize {
        self.logical_capacity_frames
    }

    pub(crate) fn buffered_frames(&self) -> usize {
        scale_frames_floor_usize(
            self.queue.len() / self.contract.channel_layout.channel_count(),
            self.stream_sample_rate,
            self.contract.sample_rate,
        )
    }

    pub(crate) fn device_evidence(&self) -> RealtimeAudioOutputDeviceEvidence {
        (*self.device_evidence).clone()
    }

    pub(crate) fn snapshot(&self) -> RealtimeAudioOutputSnapshot {
        capture_output_snapshot(
            self.contract,
            self.stream_sample_rate,
            &self.queue,
            &self.callback_control,
            &self.activation_elapsed_ns,
            &self.telemetry,
            &self.snapshot_cache,
        )
    }
}

impl RealtimeAudioOutputObserver {
    pub(crate) fn snapshot(&self) -> RealtimeAudioOutputSnapshot {
        capture_output_snapshot(
            self.contract,
            self.stream_sample_rate,
            &self.queue,
            &self.callback_control,
            &self.activation_elapsed_ns,
            &self.telemetry,
            &self.snapshot_cache,
        )
    }
}

fn scale_frames_floor_u64(frames: u64, from_rate: u32, to_rate: u32) -> u64 {
    if from_rate == to_rate {
        return frames;
    }
    (u128::from(frames) * u128::from(to_rate) / u128::from(from_rate)).min(u128::from(u64::MAX))
        as u64
}

fn scale_frames_ceil_u64(frames: u64, from_rate: u32, to_rate: u32) -> u64 {
    if from_rate == to_rate {
        return frames;
    }
    (u128::from(frames) * u128::from(to_rate))
        .div_ceil(u128::from(from_rate))
        .min(u128::from(u64::MAX)) as u64
}

fn scale_frames_floor_usize(frames: usize, from_rate: u32, to_rate: u32) -> usize {
    if from_rate == to_rate {
        return frames;
    }
    ((frames as u128) * u128::from(to_rate) / u128::from(from_rate)).min(usize::MAX as u128)
        as usize
}

fn scale_frames_ceil_usize(frames: usize, from_rate: u32, to_rate: u32) -> Option<usize> {
    if from_rate == to_rate {
        return Some(frames);
    }
    (frames as u128)
        .checked_mul(u128::from(to_rate))?
        .div_ceil(u128::from(from_rate))
        .try_into()
        .ok()
}

fn capture_output_snapshot(
    contract: RealtimeAudioOutputContract,
    stream_sample_rate: u32,
    queue: &ArrayQueue<f32>,
    callback_control: &RealtimeAudioCallbackControl,
    activation_elapsed_ns: &AtomicU64,
    telemetry: &RealtimeAudioOutputTelemetry,
    snapshot_cache: &Mutex<Option<RealtimeAudioOutputSnapshot>>,
) -> RealtimeAudioOutputSnapshot {
    // One callback updates only a fixed handful of atomics. This bound permits
    // a reader on another core to observe the publication gap without allowing
    // a broken backend to spin a control/UI thread indefinitely.
    const MAX_CAPTURE_ATTEMPTS: usize = 4_096;
    for _ in 0..MAX_CAPTURE_ATTEMPTS {
        if telemetry.snapshot_update_in_progress.load(Ordering::Acquire)
            || callback_control.snapshot_update_in_progress.load(Ordering::Acquire)
        {
            std::hint::spin_loop();
            continue;
        }
        let callback_revision = telemetry.snapshot_revision.load(Ordering::Acquire);
        let control_revision = callback_control.snapshot_revision.load(Ordering::Acquire);
        let callback_consumed_frames = telemetry.callback_consumed_frames.load(Ordering::Relaxed);
        let active_callback_consumed_frames =
            telemetry.active_callback_consumed_frames.load(Ordering::Relaxed);
        let callback_count = telemetry.callback_count.load(Ordering::Relaxed);
        let inactive_callback_frames = telemetry.inactive_callback_frames.load(Ordering::Relaxed);
        let underrun_frames = telemetry.underrun_frames.load(Ordering::Relaxed);
        let last_callback_frames = telemetry.last_callback_frames.load(Ordering::Relaxed);
        let last_callback_playback_delay_ns =
            telemetry.last_callback_playback_delay_ns.load(Ordering::Relaxed);
        let last_callback_playback_delay_uncertainty_ns =
            telemetry.last_callback_playback_delay_uncertainty_ns.load(Ordering::Relaxed);
        let last_callback_clock_offset_ns = telemetry
            .last_callback_clock_offset_available
            .load(Ordering::Relaxed)
            .then(|| telemetry.last_callback_clock_offset_ns.load(Ordering::Relaxed));
        let last_callback_elapsed_ns = telemetry.last_callback_elapsed_ns.load(Ordering::Relaxed);
        let stream_failed = telemetry.stream_failed.load(Ordering::Acquire);
        let active = callback_control.is_active();
        let activation_elapsed_ns = activation_elapsed_ns.load(Ordering::Acquire);
        // Capture time comes after the observed counters. A stable revision
        // therefore proves that no consumed frame can lie in this instant's
        // future, even if this reader was descheduled while sampling.
        let captured_at = Instant::now();
        let callback_stable = !telemetry.snapshot_update_in_progress.load(Ordering::Acquire)
            && telemetry.snapshot_revision.load(Ordering::Acquire) == callback_revision;
        let control_stable = !callback_control.snapshot_update_in_progress.load(Ordering::Acquire)
            && callback_control.snapshot_revision.load(Ordering::Acquire) == control_revision;
        if !callback_stable || !control_stable {
            std::hint::spin_loop();
            continue;
        }
        let now_ns =
            captured_at.duration_since(telemetry.origin).as_nanos().min(u64::MAX as u128) as u64;
        let snapshot = RealtimeAudioOutputSnapshot {
            captured_at,
            stream_generation: telemetry.stream_generation,
            contract,
            callback_consumed_frames: scale_frames_floor_u64(
                callback_consumed_frames,
                stream_sample_rate,
                contract.sample_rate,
            ),
            active_callback_consumed_frames: scale_frames_floor_u64(
                active_callback_consumed_frames,
                stream_sample_rate,
                contract.sample_rate,
            ),
            active_duration: active
                .then(|| Duration::from_nanos(now_ns.saturating_sub(activation_elapsed_ns))),
            callback_count,
            inactive_callback_frames: scale_frames_floor_u64(
                inactive_callback_frames,
                stream_sample_rate,
                contract.sample_rate,
            ),
            stream_sample_rate,
            stream_underrun_frames: underrun_frames,
            last_callback_frames: scale_frames_ceil_u64(
                last_callback_frames,
                stream_sample_rate,
                contract.sample_rate,
            )
            .min(u64::from(u32::MAX)) as u32,
            last_callback_playback_delay: (last_callback_elapsed_ns > 0)
                .then(|| Duration::from_nanos(last_callback_playback_delay_ns)),
            last_callback_playback_delay_uncertainty: (last_callback_elapsed_ns > 0)
                .then(|| Duration::from_nanos(last_callback_playback_delay_uncertainty_ns)),
            last_callback_clock_offset_ns,
            last_callback_age: (last_callback_elapsed_ns > 0)
                .then(|| Duration::from_nanos(now_ns.saturating_sub(last_callback_elapsed_ns))),
            buffered_frames: scale_frames_floor_usize(
                queue.len() / contract.channel_layout.channel_count(),
                stream_sample_rate,
                contract.sample_rate,
            ),
            stream_failed,
            active,
        };
        *snapshot_cache.lock() = Some(snapshot);
        return snapshot;
    }

    // A preempted callback writer may temporarily prevent a current read. Reuse
    // the last immutable fact rather than fabricating progress or declaring a
    // healthy stream failed; consumers will age that fact conservatively.
    if let Some(snapshot) = *snapshot_cache.lock() {
        return snapshot;
    }

    // Before any fact has been cached, persistent contention leaves no truthful
    // evidence to publish and must force the normal typed recovery path.
    telemetry.stream_failed.store(true, Ordering::Release);
    RealtimeAudioOutputSnapshot {
        captured_at: Instant::now(),
        stream_generation: telemetry.stream_generation,
        contract,
        callback_consumed_frames: 0,
        active_callback_consumed_frames: 0,
        active_duration: None,
        callback_count: 0,
        inactive_callback_frames: 0,
        stream_sample_rate,
        stream_underrun_frames: 0,
        last_callback_frames: 0,
        last_callback_playback_delay: None,
        last_callback_playback_delay_uncertainty: None,
        last_callback_clock_offset_ns: None,
        last_callback_age: None,
        buffered_frames: queue.len() / contract.channel_layout.channel_count(),
        stream_failed: true,
        active: false,
    }
}

#[cfg(target_os = "windows")]
fn render_f32_output_block(
    observed_at: Instant,
    data: &mut [f32],
    channels: usize,
    queue: &ArrayQueue<f32>,
    callback_control: &RealtimeAudioCallbackControl,
    telemetry: &RealtimeAudioOutputTelemetry,
    playback_delay: Duration,
    playback_delay_uncertainty: Duration,
    clock_offset_ns: Option<i64>,
) {
    let frames = data.len() / channels.max(1);
    let active_block = callback_control.begin_callback_block(telemetry);
    if !active_block {
        data.fill(0.0);
        telemetry.record_callback(
            observed_at,
            false,
            frames,
            0,
            playback_delay,
            playback_delay_uncertainty,
            clock_offset_ns,
        );
        callback_control.finish_callback_block(false, telemetry);
        return;
    }
    let mut missing_samples = 0usize;
    for sample in data {
        *sample = queue
            .pop()
            .unwrap_or_else(|| {
                missing_samples = missing_samples.saturating_add(1);
                0.0
            })
            .clamp(-1.0, 1.0);
    }
    telemetry.record_callback(
        observed_at,
        true,
        frames,
        missing_samples / channels.max(1),
        playback_delay,
        playback_delay_uncertainty,
        clock_offset_ns,
    );
    callback_control.finish_callback_block(true, telemetry);
}

#[cfg(test)]
pub(crate) fn decode_audio_file_with_ffmpeg_cli(
    path: &Path,
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
) -> Result<AudioBuffer> {
    let ffmpeg_layout = match channel_layout {
        AudioChannelLayout::Mono => Some("mono"),
        AudioChannelLayout::Stereo => Some("stereo"),
        AudioChannelLayout::Surround51Side => Some("5.1(side)"),
        AudioChannelLayout::Speakers(_) | AudioChannelLayout::Discrete(_) => None,
    }
    .ok_or_else(|| MondrianError::DecodeFailed {
        asset_id: path.display().to_string(),
        reason: format!("audio output layout {channel_layout:?} has no explicit FFmpeg lowering"),
    })?;
    let output = crate::ffmpeg_command()?
        .arg("-v")
        .arg("error")
        .arg("-i")
        .arg(path)
        .arg("-vn")
        .arg("-sn")
        .arg("-dn")
        .arg("-f")
        .arg("f32le")
        .arg("-channel_layout")
        .arg(ffmpeg_layout)
        .arg("-ac")
        .arg(channel_layout.channel_count().to_string())
        .arg("-ar")
        .arg(sample_rate.max(8_000).to_string())
        .arg("pipe:1")
        .output()
        .map_err(|e| MondrianError::DecodeFailed {
            asset_id: path.display().to_string(),
            reason: format!("调用 ffmpeg 失败: {e}"),
        })?;

    if !output.status.success() {
        return Err(MondrianError::DecodeFailed {
            asset_id: path.display().to_string(),
            reason: format!(
                "ffmpeg 解码失败: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        });
    }

    let mut samples = Vec::with_capacity(output.stdout.len() / 4);
    for chunk in output.stdout.chunks_exact(4) {
        samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }

    Ok(AudioBuffer {
        samples,
        sample_rate: sample_rate.max(8_000),
        channel_layout,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn callback_delay_names_the_counter_endpoint_on_the_exact_sample_grid() {
        use std::time::Duration;
        assert_eq!(
            super::callback_tail_playback_delay(Duration::from_millis(20), 512, 48_000),
            Ok(Duration::from_nanos(30_666_667))
        );
        assert_eq!(
            super::callback_tail_playback_delay(Duration::ZERO, 0, 48_000),
            Ok(Duration::ZERO)
        );
        assert!(super::callback_tail_playback_delay(Duration::ZERO, 1, 0).is_err());
        assert!(super::callback_tail_playback_delay(Duration::MAX, 1, 48_000).is_err());
    }

    use super::*;

    fn output_contract(
        sample_rate: u32,
        channel_layout: AudioChannelLayout,
    ) -> RealtimeAudioOutputContract {
        RealtimeAudioOutputContract {
            sample_rate,
            channel_layout,
            sample_format: crate::RealtimeAudioSampleFormat::F32,
            channel_semantics: crate::RealtimeAudioChannelSemantics::StereoConvention,
            supported_buffer_size: crate::RealtimeAudioSupportedBufferSize::Unknown,
            candidates: crate::RealtimeAudioCandidateCounts {
                enumerated: 1,
                matching_channels: 1,
                matching_sample_rate: 1,
                executable: 1,
            },
        }
    }

    fn device_evidence(
        contract: RealtimeAudioOutputContract,
    ) -> Arc<RealtimeAudioOutputDeviceEvidence> {
        Arc::new(RealtimeAudioOutputDeviceEvidence {
            host_name: "test".to_owned(),
            device_id: crate::RealtimeAudioOutputDeviceId::new("test:test-output")
                .expect("test device identity"),
            selection: crate::RealtimeAudioOutputDeviceSelection::SystemDefault,
            access_policy: crate::RealtimeAudioOutputAccessPolicy::Shared,
            share_mode: crate::RealtimeAudioOutputShareMode::Shared,
            exclusive_fallback_reason: None,
            stream_container_bits: None,
            stream_valid_bits: None,
            stream_sample_rate: contract.sample_rate,
            buffer_frames: None,
            period_100ns: None,
            was_system_default: true,
            device_name: Some("test-output".to_owned()),
            device_name_error: None,
            contract,
        })
    }

    fn output_handle(capacity_samples: usize) -> (RealtimeAudioOutputHandle, Arc<ArrayQueue<f32>>) {
        let queue = Arc::new(ArrayQueue::new(capacity_samples));
        let contract = output_contract(48_000, AudioChannelLayout::Stereo);
        (
            RealtimeAudioOutputHandle {
                contract,
                device_evidence: device_evidence(contract),
                queue: Arc::clone(&queue),
                callback_control: Arc::new(RealtimeAudioCallbackControl::new()),
                activation_elapsed_ns: Arc::new(AtomicU64::new(0)),
                telemetry: Arc::new(
                    RealtimeAudioOutputTelemetry::new().expect("allocate test stream generation"),
                ),
                snapshot_cache: Arc::new(Mutex::new(None)),
                stream_sample_rate: contract.sample_rate,
                logical_capacity_frames: capacity_samples / contract.channel_layout.channel_count(),
                rate_converter: None,
            },
            queue,
        )
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "manual physical WASAPI rate-conversion gate; requires MONDRIAN_WASAPI_EXCLUSIVE_DEVICE_ID"]
    fn external_wasapi_rate_conversion_streams_program_pcm_at_negotiated_device_rate() {
        let device_id = std::env::var("MONDRIAN_WASAPI_EXCLUSIVE_DEVICE_ID")
            .expect("set MONDRIAN_WASAPI_EXCLUSIVE_DEVICE_ID to one discovered WASAPI identity");
        let selection = RealtimeAudioOutputDeviceSelection::SpecificExclusive {
            device_id: crate::RealtimeAudioOutputDeviceId::new(device_id)
                .expect("valid WASAPI device identity"),
        };
        let (output, mut handle, observer) =
            RealtimeAudioOutput::try_new(&selection, 48_000, AudioChannelLayout::Stereo)
                .expect("open required-exclusive output");
        let evidence = handle.device_evidence();
        assert_eq!(
            evidence.share_mode,
            crate::RealtimeAudioOutputShareMode::Exclusive
        );
        assert_ne!(
            evidence.stream_sample_rate, evidence.contract.sample_rate,
            "this gate requires a device-rate fallback rather than an exact-rate endpoint"
        );

        let mut pcm = AudioBuffer::silent(48_000, AudioChannelLayout::Stereo, 48_000);
        for (frame, samples) in pcm.samples.chunks_exact_mut(2).enumerate() {
            let sample =
                0.02 * (2.0 * std::f32::consts::PI * 1_000.0 * frame as f32 / 48_000.0).sin();
            samples.fill(sample);
        }
        handle.enqueue(&pcm).expect("queue converted program PCM");
        let token = handle.deactivate().expect("obtain inactive generation token");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let activation = RealtimeAudioOutputActivation {
                observed_callback_count: handle.snapshot().callback_count,
                discarded_frames: 0,
                discard_through: 0,
            };
            match handle
                .activate_after_discard(token, activation)
                .expect("activate converted physical stream")
            {
                RealtimeAudioOutputActivationOutcome::Activated => break,
                RealtimeAudioOutputActivationOutcome::CallbackAdvanced { .. } => {
                    assert!(
                        Instant::now() < deadline,
                        "callback boundary never became available"
                    );
                    std::thread::yield_now();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
        let snapshot = handle.snapshot();
        assert!(snapshot.active);
        assert!(!snapshot.stream_failed);
        assert_eq!(snapshot.underrun_frames(), 0);
        assert!(snapshot.callback_count > 0);
        assert!(snapshot.active_callback_consumed_frames > 0);
        assert_eq!(snapshot.contract.sample_rate, 48_000);
        assert!(snapshot.active_callback_consumed_frames <= snapshot.callback_consumed_frames);
        drop(observer);
        drop(handle);
        drop(output);
    }

    #[test]
    fn physical_frame_counts_project_monotonically_to_program_rate() {
        assert_eq!(scale_frames_floor_u64(44_100, 44_100, 48_000), 48_000);
        assert_eq!(scale_frames_ceil_u64(132, 44_100, 48_000), 144);
        assert_eq!(scale_frames_floor_usize(44_099, 44_100, 48_000), 47_998);
        assert_eq!(
            scale_frames_ceil_usize(48_000, 48_000, 44_100),
            Some(44_100)
        );
    }
    #[test]
    fn callback_age_includes_work_after_delay_sampling() {
        let mut telemetry =
            RealtimeAudioOutputTelemetry::new().expect("allocate test stream generation");
        telemetry.origin = Instant::now() - Duration::from_millis(30);
        let sampled_at = telemetry.origin + Duration::from_millis(10);
        telemetry.record_callback(
            sampled_at,
            true,
            480,
            0,
            Duration::from_millis(50),
            Duration::from_millis(10),
            None,
        );
        let queue = ArrayQueue::new(2);
        let callback_control = RealtimeAudioCallbackControl::new();
        let snapshot = capture_output_snapshot(
            output_contract(48_000, AudioChannelLayout::Stereo),
            48_000,
            &queue,
            &callback_control,
            &AtomicU64::new(0),
            &telemetry,
            &Mutex::new(None),
        );
        let age = snapshot.last_callback_age.expect("sampled callback age");
        assert!(age >= Duration::from_millis(20));
        assert_eq!(
            snapshot.last_callback_playback_delay,
            Some(Duration::from_millis(50))
        );
        assert_eq!(snapshot.captured_at - age, sampled_at);
    }

    #[test]
    fn callback_telemetry_accumulates_consumption_and_underrun_without_locking() {
        let telemetry =
            RealtimeAudioOutputTelemetry::new().expect("allocate test stream generation");

        telemetry.record_callback(
            Instant::now(),
            false,
            480,
            0,
            Duration::from_millis(10),
            Duration::from_millis(10),
            None,
        );
        telemetry.record_callback(
            Instant::now(),
            true,
            480,
            32,
            Duration::from_millis(12),
            Duration::from_millis(10),
            None,
        );

        assert_eq!(
            telemetry.callback_consumed_frames.load(Ordering::Relaxed),
            960
        );
        assert_eq!(telemetry.callback_count.load(Ordering::Relaxed), 2);
        assert_eq!(
            telemetry.active_callback_consumed_frames.load(Ordering::Relaxed),
            480
        );
        assert_eq!(telemetry.underrun_frames.load(Ordering::Relaxed), 32);
        assert_eq!(
            telemetry.inactive_callback_frames.load(Ordering::Relaxed),
            480
        );
        assert_eq!(telemetry.last_callback_frames.load(Ordering::Relaxed), 480);
        assert_eq!(
            telemetry.last_callback_playback_delay_ns.load(Ordering::Relaxed),
            12_000_000
        );
    }

    #[test]
    fn concurrent_output_snapshots_never_publish_torn_callback_facts() {
        let telemetry =
            Arc::new(RealtimeAudioOutputTelemetry::new().expect("allocate test stream generation"));
        let callback_control = RealtimeAudioCallbackControl::new();
        let activation_elapsed_ns = AtomicU64::new(0);
        let queue = ArrayQueue::new(2);
        let snapshot_cache = Mutex::new(None);
        let initial = capture_output_snapshot(
            output_contract(48_000, AudioChannelLayout::Stereo),
            48_000,
            &queue,
            &callback_control,
            &activation_elapsed_ns,
            &telemetry,
            &snapshot_cache,
        );
        assert_eq!(initial.callback_count, 0);
        let writer_telemetry = Arc::clone(&telemetry);
        let writer = std::thread::spawn(move || {
            for callback in 1..=100_000 {
                writer_telemetry.record_callback(
                    Instant::now(),
                    true,
                    2,
                    1,
                    Duration::from_millis(3),
                    Duration::from_millis(1),
                    (callback % 2 == 0).then_some(-callback),
                );
                // A physical backend always has a non-callback interval. Yield
                // explicitly so this stress test preserves that contract while
                // still exercising far more updates than realtime playback.
                std::thread::yield_now();
            }
        });

        while !writer.is_finished() {
            let snapshot = capture_output_snapshot(
                output_contract(48_000, AudioChannelLayout::Stereo),
                48_000,
                &queue,
                &callback_control,
                &activation_elapsed_ns,
                &telemetry,
                &snapshot_cache,
            );
            assert!(!snapshot.stream_failed);
            assert_eq!(
                snapshot.callback_consumed_frames,
                snapshot.callback_count * 2
            );
            assert_eq!(
                snapshot.active_callback_consumed_frames,
                snapshot.callback_count * 2
            );
            assert_eq!(snapshot.underrun_frames(), snapshot.callback_count);
            let callback = snapshot.callback_count as i64;
            assert_eq!(
                snapshot.last_callback_clock_offset_ns,
                (callback > 0 && callback % 2 == 0).then_some(-callback)
            );
            if snapshot.callback_count > 0 {
                assert_eq!(snapshot.last_callback_frames, 2);
                assert_eq!(
                    snapshot.last_callback_playback_delay,
                    Some(Duration::from_millis(3))
                );
            }
        }
        writer.join().expect("callback writer");

        let snapshot = capture_output_snapshot(
            output_contract(48_000, AudioChannelLayout::Stereo),
            48_000,
            &queue,
            &callback_control,
            &activation_elapsed_ns,
            &telemetry,
            &snapshot_cache,
        );
        assert_eq!(snapshot.callback_count, 100_000);
        assert_eq!(snapshot.callback_consumed_frames, 200_000);
        assert_eq!(snapshot.active_callback_consumed_frames, 200_000);
        assert_eq!(snapshot.underrun_frames(), 100_000);
        assert_eq!(snapshot.last_callback_clock_offset_ns, Some(-100_000));
    }

    #[test]
    fn deactivation_waits_for_an_already_started_active_callback_block() {
        let (handle, _) = output_handle(16);
        let initial = handle.deactivate().expect("initial quiescence");
        handle.activate(initial).expect("activate test interval");
        assert!(handle.callback_control.begin_callback_block(&handle.telemetry));

        let deactivation = handle.deactivate().expect("checked deactivation");
        assert!(!handle.is_quiescent(deactivation).expect("query quiescence"));

        handle.telemetry.record_callback(
            Instant::now(),
            true,
            4,
            0,
            Duration::ZERO,
            Duration::ZERO,
            None,
        );
        handle.callback_control.finish_callback_block(true, &handle.telemetry);
        assert!(handle.is_quiescent(deactivation).expect("query quiescence"));
        assert_eq!(
            handle.telemetry.active_callback_consumed_frames.load(Ordering::Acquire),
            4
        );
    }

    #[test]
    fn output_snapshot_never_rounds_a_physical_underrun_down_to_zero() {
        let (mut handle, _) = output_handle(16);
        handle.stream_sample_rate = handle.contract.sample_rate * 2;
        let observe = || {
            handle.telemetry.record_callback(
                Instant::now(),
                true,
                1,
                1,
                Duration::ZERO,
                Duration::ZERO,
                None,
            );
            handle.snapshot()
        };
        let first = observe();
        assert_eq!(first.active_callback_consumed_frames, 0);
        assert_eq!(first.stream_underrun_frames, 1);
        assert_eq!(first.underrun_frames(), 1);
        assert!(!first.underrun_reaches(0, 1));
        let second = observe();
        assert_eq!(second.active_callback_consumed_frames, 1);
        assert_eq!(second.underrun_frames(), 1);
        assert!(second.underrun_reaches(0, 1));
        assert_eq!(
            second.underrun_frames_since(first.stream_underrun_frames),
            1
        );
        assert!(!second.underrun_reaches(first.stream_underrun_frames, 1));
    }

    #[test]
    fn inactive_callbacks_never_advance_the_active_media_counter() {
        let (mut handle, _) = output_handle(16);
        handle.stream_sample_rate = handle.contract.sample_rate / 2;
        let retirement = handle.deactivate().expect("test output is quiesced");
        assert!(!handle.callback_control.begin_callback_block(&handle.telemetry));
        let silent_frames = 512;
        handle.telemetry.record_callback(
            Instant::now(),
            false,
            silent_frames,
            0,
            Duration::ZERO,
            Duration::ZERO,
            None,
        );

        handle.callback_control.finish_callback_block(false, &handle.telemetry);
        let before = handle.snapshot();
        assert_eq!(before.callback_consumed_frames, 2 * silent_frames as u64);
        assert_eq!(
            before.inactive_callback_frames,
            before.callback_consumed_frames
        );
        assert_eq!(before.active_callback_consumed_frames, 0);
        assert_eq!(before.underrun_frames(), 0);

        handle.activate(retirement).expect("reactivate the same stream");
        let resumed = handle.snapshot();
        assert!(resumed.active);
        assert_eq!(resumed.stream_generation, before.stream_generation);
        assert_eq!(
            resumed.inactive_callback_frames,
            before.inactive_callback_frames
        );
    }

    #[test]
    fn active_media_counter_overflow_marks_stream_failed_without_wrapping() {
        let telemetry =
            RealtimeAudioOutputTelemetry::new().expect("allocate test stream generation");
        telemetry.active_callback_consumed_frames.store(u64::MAX - 1, Ordering::Release);

        telemetry.record_callback(
            Instant::now(),
            true,
            2,
            0,
            Duration::ZERO,
            Duration::ZERO,
            None,
        );

        assert_eq!(
            telemetry.active_callback_consumed_frames.load(Ordering::Acquire),
            u64::MAX - 1
        );
        assert!(telemetry.stream_failed.load(Ordering::Acquire));
    }

    #[test]
    fn exhausted_quiescence_revision_forces_inactive_without_reusing_identity() {
        let (handle, _) = output_handle(16);
        handle.callback_control.deactivation_revision.store(u64::MAX, Ordering::Release);
        handle
            .callback_control
            .callback_entry
            .fetch_or(RealtimeAudioCallbackControl::ACTIVE, Ordering::AcqRel);

        assert!(matches!(
            handle.validate_deactivation(),
            Err(RealtimeAudioOutputControlError::QuiescenceRevisionExhausted { .. })
        ));
        assert!(matches!(
            handle.deactivate(),
            Err(RealtimeAudioOutputControlError::QuiescenceRevisionExhausted { .. })
        ));
        assert!(!handle.callback_control.is_active());
        assert_eq!(
            handle.callback_control.deactivation_revision.load(Ordering::Acquire),
            u64::MAX
        );
    }

    #[test]
    fn stream_generation_allocator_issues_max_once_then_fails_closed() {
        let last_issued = AtomicU64::new(u64::MAX - 1);

        assert_eq!(
            allocate_stream_generation(&last_issued).expect("allocate final stream generation"),
            u64::MAX
        );
        assert!(matches!(
            allocate_stream_generation(&last_issued),
            Err(RealtimeAudioOutputCreateError::StreamGenerationExhausted)
        ));
        assert_eq!(last_issued.load(Ordering::Acquire), u64::MAX);
    }

    #[test]
    fn output_enqueue_rejects_capacity_before_admitting_any_sample() {
        let (mut handle, queue) = output_handle(4);
        queue.push(0.25).expect("prefill");
        queue.push(0.5).expect("prefill");
        let buffer = AudioBuffer::silent(48_000, AudioChannelLayout::Stereo, 2);

        let result = handle.enqueue(&buffer);

        assert_eq!(
            result,
            Err(RealtimeAudioOutputEnqueueError::InsufficientCapacity {
                required_samples: 4,
                available_samples: 2,
            })
        );
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.pop(), Some(0.25));
        assert_eq!(queue.pop(), Some(0.5));
    }

    #[test]
    fn resampled_enqueue_preserves_pending_frames_on_capacity_refusal() {
        let mut reference = OutputSampleRateConverter::new(48_000, 44_100, 2).unwrap();
        let mut buffer = AudioBuffer::silent(48_000, AudioChannelLayout::Stereo, 1024);
        for (index, sample) in buffer.samples.iter_mut().enumerate() {
            *sample = (index % 71) as f32 / 71.0;
        }
        let capacity = reference.maximum_output_samples(buffer.samples.len()).unwrap();
        let expected = reference.process(&buffer.samples).unwrap();
        assert!(!expected.is_empty());
        let (mut handle, queue) = output_handle(capacity);
        handle.stream_sample_rate = 44_100;
        handle.rate_converter = Some(OutputSampleRateConverter::new(48_000, 44_100, 2).unwrap());
        let mut prefix = buffer.clone();
        buffer.samples = prefix.samples.split_off(2);
        handle.enqueue(&prefix).unwrap();
        assert!(queue.is_empty());
        queue.push(0.125).unwrap();
        queue.push(0.25).unwrap();
        assert_eq!(
            handle.enqueue(&buffer),
            Err(RealtimeAudioOutputEnqueueError::InsufficientCapacity {
                required_samples: capacity,
                available_samples: capacity - 2,
            })
        );
        assert_eq!(queue.pop(), Some(0.125));
        assert_eq!(queue.pop(), Some(0.25));
        handle.enqueue(&buffer).unwrap();
        assert_eq!(queue.len(), expected.len());
        for &sample in expected {
            assert_eq!(queue.pop(), Some(sample));
        }
    }

    #[test]
    fn output_enqueue_rejects_rate_layout_and_partial_frames_without_mutation() {
        let (mut handle, queue) = output_handle(16);
        let wrong_rate = AudioBuffer::silent(44_100, AudioChannelLayout::Stereo, 1);
        assert!(matches!(
            handle.enqueue(&wrong_rate),
            Err(RealtimeAudioOutputEnqueueError::SampleRateMismatch { .. })
        ));
        let wrong_layout = AudioBuffer::silent(48_000, AudioChannelLayout::Mono, 1);
        assert!(matches!(
            handle.enqueue(&wrong_layout),
            Err(RealtimeAudioOutputEnqueueError::ChannelLayoutMismatch { .. })
        ));
        let partial = AudioBuffer {
            samples: vec![0.0; 3],
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Stereo,
        };
        assert!(matches!(
            handle.enqueue(&partial),
            Err(RealtimeAudioOutputEnqueueError::IncompleteInterleavedFrame { .. })
        ));
        assert!(queue.is_empty());
    }

    #[test]
    fn activation_missed_while_trimming_keeps_the_remaining_prefix_exact() {
        use RealtimeAudioOutputActivationOutcome::{Activated, CallbackAdvanced};

        let (mut handle, queue) = output_handle(16);
        handle.stream_sample_rate = handle.contract.sample_rate / 2;
        for sample in [0.1, 0.1, 0.2, 0.2, 0.3, 0.3] {
            queue.push(sample).expect("queue complete stereo frames");
        }
        let token = handle.deactivate().expect("quiescent output");
        let activation = RealtimeAudioOutputActivation {
            observed_callback_count: 0,
            discarded_frames: 0,
            discard_through: 1,
        };
        let raced = handle.callback_control.activate_with_preparation(
            token,
            activation,
            &handle.telemetry,
            &handle.activation_elapsed_ns,
            || {
                handle.discard_frames(0, 1)?;
                assert!(!handle.callback_control.begin_callback_block(&handle.telemetry));
                handle.callback_control.finish_callback_block(false, &handle.telemetry);
                Ok(())
            },
        );
        assert_eq!(raced, Ok(CallbackAdvanced { discarded_frames: 1 }));
        assert!(!handle.callback_control.is_active());
        assert_eq!(queue.len(), 4);

        // Two logical frames at this rate still name one physical frame.
        let retry = RealtimeAudioOutputActivation {
            observed_callback_count: 1,
            discarded_frames: 1,
            discard_through: 2,
        };
        assert_eq!(handle.activate_after_discard(token, retry), Ok(Activated));
        assert!(handle.callback_control.begin_callback_block(&handle.telemetry));
        assert_eq!((queue.pop(), queue.pop()), (Some(0.2), Some(0.2)));
        handle.callback_control.finish_callback_block(true, &handle.telemetry);
    }

    #[test]
    fn exact_prefix_discard_rejects_shortage_without_partial_mutation() {
        let (handle, queue) = output_handle(16);
        for sample in [0.1, 0.2, 0.3, 0.4] {
            queue.push(sample).expect("prefill complete stereo frames");
        }

        assert_eq!(
            handle.discard_frames(0, 3),
            Err(
                RealtimeAudioOutputControlError::InsufficientBufferedFrames {
                    requested_frames: 3,
                    buffered_frames: 2,
                }
            )
        );
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.pop(), Some(0.1));
        assert_eq!(queue.pop(), Some(0.2));
        assert_eq!(queue.pop(), Some(0.3));
        assert_eq!(queue.pop(), Some(0.4));
    }
}
