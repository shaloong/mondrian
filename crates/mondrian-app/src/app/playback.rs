use super::product_action::TimelineSeekPayload;
use super::timeline_position::lower_nearest_sequence_frame;
use super::*;
mod host_output_fader;
mod source_preparation;
use crate::app::AppMessage;
use mondrian_core::{AudioSampleLoop, TimelineTimeRange};
pub(super) use source_preparation::AudioSourcePreparation;
use source_preparation::{AudioPreparationBinding, AudioPreparationTarget};

const MAX_PLAYBACK_WAKE_DELAY: Duration = Duration::from_millis(100);
const AUDIO_CALLBACK_STALE_AFTER: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioOutputClockCommit {
    Observe,
    #[cfg_attr(not(any(test, feature = "validation")), allow(dead_code))]
    Hold,
}

/// Prepared timeline audio source owned by the App playback adapter.
pub(super) struct PreparedTimelineAudioSource {
    renderer: Arc<TimelineAudioPcmRenderer>,
    continuity_model: AudioPcmContinuityModel,
    meter_observer: mondrian_audio::AudioMeterObserver,
    delivery_evidence: mondrian_audio::AudioDeliveryEvidence,
    authoring_session_id: AuthoringSessionId,
    sequence_id: SequenceId,
}

/// Owned inputs to the existing Audio Graph build. Only App can install the
/// result into Media or publish a transport change.
struct TimelineAudioPreparation {
    authoring_session_id: AuthoringSessionId,
    author: mondrian_editor_state::AuthorExecutionSnapshot,
    sequence: Sequence,
    sequences: Vec<Sequence>,
    library: Arc<AssetLibrary>,
    source_cache: Arc<AudioSourceCache>,
    runtime_grant: mondrian_audio::AudioRuntimeResourceGrant,
    audition: mondrian_audio::AudioAuditionOverlay,
    sample_rate: u32,
    output_layout: AudioChannelLayout,
    max_block_frames: usize,
    processor_resolver: Arc<dyn AudioProcessorResolver>,
    native_child_settlement: Option<mondrian_core::NativeChildSettlementRegistrar>,
}

impl TimelineAudioPreparation {
    fn prepare(self, action: &str) -> mondrian_core::Result<Option<PreparedTimelineAudioSource>> {
        // The permission checks are short. Building or disposing a Runtime can
        // invoke foreign code and must happen outside either guard.
        drop(
            self.author
                .enter_commit()
                .map_err(|error| transport_action_error(action, error))?,
        );
        let sequence_id = self.sequence.id;
        let prepared = TimelineAudioPcmRenderer::new_with_processor_resolver(
            self.sequence,
            self.sequences,
            self.library,
            self.source_cache,
            self.runtime_grant,
            self.audition,
            self.sample_rate,
            self.output_layout,
            self.max_block_frames,
            self.processor_resolver.as_ref(),
            self.native_child_settlement,
        );
        drop(
            self.author
                .enter_commit()
                .map_err(|error| transport_action_error(action, error))?,
        );
        let mut renderer = prepared.map_err(|error| transport_action_error(action, error))?;
        renderer.bind_author_snapshot(self.author);
        if !renderer.execution_demand().requires_execution() {
            return Ok(None);
        }
        Ok(Some(PreparedTimelineAudioSource {
            continuity_model: renderer.continuity_model(),
            meter_observer: renderer.meter_observer(),
            delivery_evidence: renderer.delivery_evidence(),
            renderer: Arc::new(renderer),
            authoring_session_id: self.authoring_session_id,
            sequence_id,
        }))
    }
}

/// Derived execution binding, never a second authoring or clock authority.
#[derive(Debug, PartialEq)]
pub(super) struct AudioPlaybackAuthorBinding {
    session_id: AuthoringSessionId,
    root_sequence_id: mondrian_core::SequenceId,
    closure: mondrian_audio::AudioDependencyClosure,
    asset_library_revision: Option<u64>,
    sample_rate: u32,
}

pub(super) enum AppAudioPlayback {
    Available(Box<AudioPlayback>),
    Unavailable { sample_rate: u32, reason: String },
}

/// App-lifetime carry-forward for cumulative Audio failures when an execution
/// owner is terminally replaced.
#[cfg(any(test, feature = "validation"))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct AudioEnduranceFailureLedger {
    render_substitutions: u64,
    render_generation_recoveries: u64,
    underrun_recoveries: u64,
    backend_losses: u64,
    deactivation_failures: u64,
}

#[cfg(any(test, feature = "validation"))]
impl AudioEnduranceFailureLedger {
    fn absorb(&mut self, retired: AudioPlaybackSnapshot) {
        self.render_substitutions =
            self.render_substitutions.saturating_add(retired.render_substitution_count);
        self.render_generation_recoveries = self
            .render_generation_recoveries
            .saturating_add(retired.render_generation_recovery_count);
        self.underrun_recoveries =
            self.underrun_recoveries.saturating_add(retired.underrun_recovery_count);
        self.backend_losses =
            self.backend_losses.saturating_add(retired.output_lifecycle.backend_loss_count);
        self.deactivation_failures = self
            .deactivation_failures
            .saturating_add(retired.output_lifecycle.deactivation_failed_count);
    }

    fn project(self, mut current: AudioPlaybackSnapshot) -> AudioPlaybackSnapshot {
        current.render_substitution_count =
            current.render_substitution_count.saturating_add(self.render_substitutions);
        current.render_generation_recovery_count = current
            .render_generation_recovery_count
            .saturating_add(self.render_generation_recoveries);
        current.underrun_recovery_count =
            current.underrun_recovery_count.saturating_add(self.underrun_recoveries);
        current.output_lifecycle.backend_loss_count =
            current.output_lifecycle.backend_loss_count.saturating_add(self.backend_losses);
        current.output_lifecycle.deactivation_failed_count = current
            .output_lifecycle
            .deactivation_failed_count
            .saturating_add(self.deactivation_failures);
        current
    }
}

impl AppAudioPlayback {
    pub(super) fn new(config: mondrian_media::AudioPlaybackConfig) -> Self {
        match AudioPlayback::new(config) {
            Ok(playback) => Self::Available(Box::new(playback)),
            Err(error) => {
                let reason = error.to_string();
                tracing::error!(%reason, "Audio Playback execution is unavailable; transport will remain Synthetic-mastered");
                Self::Unavailable { sample_rate: config.sample_rate, reason }
            }
        }
    }

    fn output_layout(&self) -> Option<AudioChannelLayout> {
        match self {
            Self::Available(playback) => Some(playback.output_layout()),
            Self::Unavailable { .. } => None,
        }
    }

    fn render_chunk_frames(&self) -> Option<usize> {
        match self {
            Self::Available(playback) => Some(playback.render_chunk_frames()),
            Self::Unavailable { .. } => None,
        }
    }

    fn native_child_settlement_registrar(
        &self,
    ) -> Option<mondrian_core::NativeChildSettlementRegistrar> {
        match self {
            // The same Media tracker has already recorded an acquisition error.
            // Continue the original constructor; None never asserts no children.
            Self::Available(playback) => playback.native_child_settlement_registrar().ok(),
            Self::Unavailable { .. } => None,
        }
    }

    fn begin_endurance_shutdown(&mut self) {
        if let Self::Available(playback) = self {
            playback.begin_shutdown();
        }
    }

    #[cfg(test)]
    fn shutdown_and_wait(
        &mut self,
        sample_rate: u32,
    ) -> mondrian_media::AudioPlaybackShutdownEvidence {
        let retired = std::mem::replace(
            self,
            Self::Unavailable {
                sample_rate,
                reason: "Audio Playback was synchronously retired".to_owned(),
            },
        );
        match retired {
            Self::Available(playback) => (*playback).shutdown_and_wait(),
            Self::Unavailable { .. } => mondrian_media::AudioPlaybackShutdownEvidence::no_owner(),
        }
    }

    fn shutdown_until(
        &mut self,
        sample_rate: u32,
        deadline: Instant,
    ) -> mondrian_media::AudioPlaybackShutdownEvidence {
        self.begin_endurance_shutdown();
        let retired = std::mem::replace(
            self,
            Self::Unavailable {
                sample_rate,
                reason: "Audio Playback was synchronously retired".to_owned(),
            },
        );
        match retired {
            Self::Available(playback) => (*playback).shutdown_until(deadline),
            Self::Unavailable { .. } => mondrian_media::AudioPlaybackShutdownEvidence::no_owner(),
        }
    }

    fn execution_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }

    fn unavailable_reason(&self) -> Option<&str> {
        match self {
            Self::Available(_) => None,
            Self::Unavailable { reason, .. } => Some(reason),
        }
    }

    fn validate_anchor(&self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.validate_anchor(anchor),
            Self::Unavailable { sample_rate, .. } => {
                mondrian_media::validate_audio_playback_anchor(anchor, *sample_rate)
            }
        }
    }

    fn prepare(
        &mut self,
        anchor: AudioSamplePosition,
        renderer: Arc<dyn AudioPcmRenderer>,
        continuity_model: AudioPcmContinuityModel,
        sample_loop: Option<AudioSampleLoop>,
    ) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => {
                playback.prepare_with_loop(anchor, renderer, continuity_model, sample_loop)
            }
            Self::Unavailable { sample_rate, .. } => {
                let validation =
                    mondrian_media::validate_audio_playback_anchor(anchor, *sample_rate);
                mondrian_media::handoff_unqualified_audio_pcm_renderer(renderer);
                validation
            }
        }
    }

    pub(super) fn matches_source_weak(
        &self,
        renderer: &std::sync::Weak<dyn AudioPcmRenderer>,
    ) -> bool {
        match self {
            Self::Available(playback) => playback.matches_source_weak(renderer),
            Self::Unavailable { .. } => false,
        }
    }

    fn request_source_close(
        &mut self,
        expected: &Arc<dyn AudioPcmRenderer>,
        anchor: AudioSamplePosition,
    ) -> Result<mondrian_media::AudioPcmSourceCloseTicket, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.request_source_close(expected, anchor),
            Self::Unavailable { .. } => Err(AudioPlaybackError::ExecutionUnavailable),
        }
    }

    pub(super) fn source_close_status<'a>(
        &'a self,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
    ) -> Result<mondrian_media::AudioPcmSourceCloseStatus<'a>, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.source_close_status(ticket),
            Self::Unavailable { .. } => Err(AudioPlaybackError::ExecutionUnavailable),
        }
    }

    fn finish_source_close(
        &mut self,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
        anchor: AudioSamplePosition,
    ) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.finish_source_close(ticket, anchor),
            Self::Unavailable { .. } => Err(AudioPlaybackError::ExecutionUnavailable),
        }
    }

    pub(super) fn cancel_source_close(
        &mut self,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
    ) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.cancel_source_close(ticket),
            Self::Unavailable { .. } => Err(AudioPlaybackError::ExecutionUnavailable),
        }
    }

    pub(super) fn native_editor_source_available(&self) -> bool {
        match self {
            Self::Available(playback) => playback.native_editor_source_available(),
            Self::Unavailable { .. } => false,
        }
    }

    pub(super) fn native_port_names_source(
        &self,
    ) -> Option<mondrian_media::AudioNativePortNamesSource> {
        match self {
            Self::Available(playback) => playback.native_port_names_source(),
            Self::Unavailable { .. } => None,
        }
    }

    pub(super) fn request_native_port_names(
        &mut self,
        query: mondrian_core::NativeAudioPortNamesQuery,
    ) -> bool {
        match self {
            Self::Available(playback) => playback.request_native_port_names(query),
            Self::Unavailable { .. } => false,
        }
    }

    pub(super) fn request_native_parameter_query(
        &mut self,
        ticket: std::num::NonZeroU64,
        query: mondrian_core::NativeAudioParameterQuery,
    ) -> Result<Result<(), mondrian_core::NativeAudioParameterQueryRefusal>, AudioPlaybackError>
    {
        match self {
            Self::Available(playback) => playback.request_native_parameter_query(ticket, query),
            Self::Unavailable { .. } => Ok(Err(
                mondrian_core::NativeAudioParameterQueryRefusal::Unavailable,
            )),
        }
    }

    pub(super) fn request_native_audio_editor(
        &mut self,
        intent: mondrian_core::NativeAudioEditorControlIntent,
    ) -> Result<mondrian_core::NativeAudioEditorControlSubmission, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.request_native_audio_editor(intent),
            Self::Unavailable { .. } => {
                Ok(mondrian_core::NativeAudioEditorControlSubmission::Refused(
                    mondrian_core::NativeAudioEditorControlRefusal::UnsupportedAdapter,
                ))
            }
        }
    }

    pub(super) fn request_native_audio_author_handoff(
        &mut self,
        request: Box<dyn mondrian_media::AudioPcmNativeAuthorHandoff>,
    ) -> Result<bool, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.request_native_author_handoff(request),
            Self::Unavailable { .. } => {
                drop(request);
                Ok(false)
            }
        }
    }

    fn seek_native_reprepare(
        &mut self,
        generation: u64,
        anchor: AudioSamplePosition,
    ) -> Result<bool, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.seek_native_reprepare(generation, anchor),
            Self::Unavailable { .. } => Ok(false),
        }
    }

    fn finish_native_reprepare(
        &mut self,
        generation: u64,
        anchor: AudioSamplePosition,
    ) -> Result<bool, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.finish_native_reprepare(generation, anchor),
            Self::Unavailable { .. } => Ok(false),
        }
    }

    fn finish_native_author_state_entry(
        &mut self,
        target: mondrian_core::NativeAudioEditorTarget,
        anchor: AudioSamplePosition,
    ) -> Result<bool, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.finish_native_author_state_entry(target, anchor),
            Self::Unavailable { .. } => Ok(false),
        }
    }

    pub(super) fn native_control_hold_generation(&self) -> Option<u64> {
        match self {
            Self::Available(playback) => playback.native_control_hold_generation(),
            Self::Unavailable { .. } => None,
        }
    }

    fn native_author_state_entry_target(&self) -> Option<mondrian_core::NativeAudioEditorTarget> {
        match self {
            Self::Available(playback) => playback.native_author_state_entry_target(),
            Self::Unavailable { .. } => None,
        }
    }

    fn native_editor_cleanup_target(&self) -> Option<mondrian_core::NativeAudioEditorTarget> {
        match self {
            Self::Available(playback) => playback.native_editor_cleanup_target(),
            Self::Unavailable { .. } => None,
        }
    }

    fn has_retained_native_reprepare(&self) -> bool {
        matches!(self, Self::Available(playback) if playback.has_retained_native_reprepare())
    }

    fn native_reprepare_refused_generation(&self) -> Option<u64> {
        match self {
            Self::Available(playback) => playback.native_reprepare_refused_generation(),
            Self::Unavailable { .. } => None,
        }
    }

    fn native_reprepare_pending_generation(&self) -> Option<u64> {
        match self {
            Self::Available(playback) => playback.native_reprepare_pending_generation(),
            Self::Unavailable { .. } => None,
        }
    }

    fn finalize_native_control_anchor(
        &mut self,
        generation: u64,
        anchor: AudioSamplePosition,
    ) -> Result<bool, AudioPlaybackError> {
        match self {
            Self::Available(playback) => {
                playback.finalize_native_control_anchor(generation, anchor)
            }
            Self::Unavailable { .. } => Ok(false),
        }
    }

    fn clear_source(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.clear_source(anchor),
            Self::Unavailable { sample_rate, .. } => {
                mondrian_media::validate_audio_playback_anchor(anchor, *sample_rate)
            }
        }
    }

    fn reprime(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.reprime(anchor),
            Self::Unavailable { sample_rate, .. } => {
                mondrian_media::validate_audio_playback_anchor(anchor, *sample_rate)
            }
        }
    }

    fn suspend(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.suspend(anchor),
            Self::Unavailable { sample_rate, .. } => {
                mondrian_media::validate_audio_playback_anchor(anchor, *sample_rate)
            }
        }
    }

    fn recover_at(&mut self, anchor: AudioSamplePosition) -> Result<(), AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.recover_at(anchor),
            Self::Unavailable { sample_rate, .. } => {
                mondrian_media::validate_audio_playback_anchor(anchor, *sample_rate)
            }
        }
    }

    fn poll(
        &mut self,
        mode: AudioPlaybackMode,
        position: AudioSamplePosition,
    ) -> Result<AudioPlaybackPoll, AudioPlaybackError> {
        match self {
            Self::Available(playback) => playback.poll(mode, position),
            Self::Unavailable { sample_rate, .. } => {
                mondrian_media::validate_audio_playback_anchor(position, *sample_rate)?;
                Ok(AudioPlaybackPoll {
                    snapshot: AudioPlaybackSnapshot::execution_unavailable(),
                    events: Vec::new(),
                })
            }
        }
    }

    fn snapshot(&self, mode: AudioPlaybackMode) -> AudioPlaybackSnapshot {
        match self {
            Self::Available(playback) => playback.snapshot(mode),
            Self::Unavailable { .. } => AudioPlaybackSnapshot::execution_unavailable(),
        }
    }

    fn latest_output_device_evidence(
        &self,
    ) -> Option<mondrian_media::RealtimeAudioOutputDeviceEvidence> {
        match self {
            Self::Available(playback) => playback.latest_output_device_evidence().cloned(),
            Self::Unavailable { .. } => None,
        }
    }

    fn set_output_device_selection(
        &self,
        selection: mondrian_media::RealtimeAudioOutputDeviceSelection,
    ) -> bool {
        match self {
            Self::Available(playback) => playback.set_output_device_selection(selection),
            Self::Unavailable { .. } => false,
        }
    }

    fn output_device_selection(&self) -> mondrian_media::RealtimeAudioOutputDeviceSelection {
        match self {
            Self::Available(playback) => playback.output_device_selection(),
            Self::Unavailable { .. } => {
                mondrian_media::RealtimeAudioOutputDeviceSelection::SystemDefault
            }
        }
    }

    #[cfg(all(feature = "validation", test))]
    fn request_controlled_output_recycle(
        &self,
        expected_stream_generation: u64,
    ) -> Result<(), mondrian_media::AudioPlaybackValidationError> {
        match self {
            Self::Available(playback) => {
                playback.request_controlled_output_recycle(expected_stream_generation)
            }
            Self::Unavailable { .. } => {
                Err(mondrian_media::AudioPlaybackValidationError::UnsupportedAdapter)
            }
        }
    }
}

impl AppState {
    #[cfg(test)]
    pub(crate) fn audio_output_layout_for_test(&self) -> Option<AudioChannelLayout> {
        self.audio_playback.output_layout()
    }

    /// Snapshot the machine-local audio-output intent without polling playback.
    pub fn audio_output_device_selection(
        &self,
    ) -> mondrian_media::RealtimeAudioOutputDeviceSelection {
        self.audio_playback.output_device_selection()
    }

    /// Publish a latest-wins user/runtime audio-output selection.
    ///
    /// This preference is deliberately outside Project authoring. A changed
    /// selection rotates the concrete stream through the existing
    /// Audio→Synthetic→Audio generation handoff on subsequent playback polls.
    pub fn set_audio_output_device_selection(
        &self,
        selection: mondrian_media::RealtimeAudioOutputDeviceSelection,
    ) -> bool {
        self.audio_playback.set_output_device_selection(selection)
    }
}

/// Result category for one playback clock advance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackAdvanceStatus {
    /// Playback is not currently running.
    Idle,
    /// Playback is running, but elapsed time has not crossed a frame boundary.
    WaitingForFrame,
    /// Playback advanced to another timeline frame.
    Advanced,
    /// Playback reached the final content frame and paused there.
    ReachedEnd,
}

/// Observable result of advancing the playback clock once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackAdvance {
    /// Frame before the clock tick.
    pub previous_frame: i64,
    /// Frame after the clock tick.
    pub current_frame: i64,
    /// Number of timeline frames crossed by this tick.
    pub frames_advanced: i64,
    /// High-level outcome.
    pub status: PlaybackAdvanceStatus,
}

/// Accepted result of one exact Frame Presentation Ticket completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePresentationCompletion {
    delivery: FrameDelivery,
    transport_changed: bool,
}

impl FramePresentationCompletion {
    /// Authoritative terminal delivery classified by the Playback ticket.
    pub const fn delivery(self) -> FrameDelivery {
        self.delivery
    }

    /// Whether accepting the delivery changed the public transport snapshot.
    pub const fn transport_changed(self) -> bool {
        self.transport_changed
    }
}

/// Result of atomically arbitrating output publication and one exact Frame
/// Presentation Ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePresentationDisposition {
    /// Output publication succeeded and consumed an exact presentable demand.
    Presented(FramePresentationCompletion),
    /// Output publication succeeded while no Playback demand existed.
    NoDemand,
    /// The exact demand was consumed as Late and the output was not published.
    DroppedLate(FramePresentationCompletion),
    /// The output adapter rejected publication; the demand remains pending.
    OutputRejected,
    /// The ticket was absent or stale while another demand retained authority.
    LostAuthority,
}

/// Prepared, single-consumption publication at the presentation commit seam.
///
/// `prepare` must finish every fallible or potentially blocking operation
/// before constructing this value. The carried commit is then a bounded,
/// infallible visibility change such as replacing the current Viewer output.
/// Keeping preparation outside [`AppState::finalize_frame_presentation`]
/// ensures that the authoritative timestamp is sampled immediately before the
/// Playback delivery and output become current together.
pub(crate) enum FramePresentationPublication<C> {
    /// A fully prepared output whose commit cannot reject publication.
    Prepared(C),
    /// Preparation rejected the output before anything became current.
    Rejected,
}

impl<C> FramePresentationPublication<C> {
    /// Bind one bounded, infallible visibility commit to a prepared output.
    pub(crate) const fn prepared(commit: C) -> Self {
        Self::Prepared(commit)
    }
}

impl FramePresentationPublication<fn()> {
    /// Reject publication before the presentation commit boundary.
    pub(crate) const fn rejected() -> Self {
        Self::Rejected
    }
}

/// Result of checking exact presentation authority before GPU work starts.
///
/// This seam never publishes output. It only permits useful work, consumes an
/// already-expired exact demand as `Late`, or reports that the captured ticket
/// no longer owns terminal authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePresentationPreflight {
    /// The ticket remains presentable, or no Playback demand exists.
    MaySubmit,
    /// The exact demand was already late and was consumed without GPU work.
    DroppedLate(FramePresentationCompletion),
    /// The ticket is absent/stale while another demand retains authority.
    LostAuthority,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AppliedFrameDelivery {
    accepted: bool,
    snapshot_changed: bool,
}

/// Exact result of applying a timestamp-free Frame Delivery candidate.
///
/// Acceptance and visible Transport mutation are separate facts: consuming a
/// demand while already in the same recovery state can be accepted without
/// changing the public Playback snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameDeliveryCandidateReceipt {
    accepted: bool,
    transport_changed: bool,
}

impl FrameDeliveryCandidateReceipt {
    pub(crate) const fn accepted(self) -> bool {
        self.accepted
    }

    pub(crate) const fn transport_changed(self) -> bool {
        self.transport_changed
    }
}

impl PlaybackAdvance {
    /// Return whether UI models should refresh for this playback tick.
    pub fn requires_refresh(self) -> bool {
        matches!(
            self.status,
            PlaybackAdvanceStatus::Advanced | PlaybackAdvanceStatus::ReachedEnd
        )
    }
}

impl AppState {
    fn playback_time_base(&self) -> Rational {
        self.viewer_sequence().map(Sequence::time_base).unwrap_or(Rational::new(1, 25))
    }

    fn viewer_last_content_frame(&self) -> mondrian_core::Result<i64> {
        self.viewer_sequence().map_or(Ok(0), Sequence::last_content_frame)
    }

    /// Project author generation changes invalidate execution snapshots, even
    /// when the active root revision is unchanged (nested edits or proxy mode).
    /// Playback alone issues the replacement presentation authority.
    #[cfg(test)]
    pub(super) fn synchronize_playback_authoring_binding(&mut self) -> mondrian_core::Result<()> {
        self.synchronize_playback_authoring_binding_at(Instant::now())
    }

    pub(super) fn synchronize_playback_authoring_binding_at(
        &mut self,
        observed_at: Instant,
    ) -> mondrian_core::Result<()> {
        self.reconcile_parked_program_transport(None, observed_at)?;
        self.revise_viewer_transport_binding_at(observed_at)
    }

    pub(super) fn revise_viewer_transport_binding_at(
        &mut self,
        observed_at: Instant,
    ) -> mondrian_core::Result<()> {
        let Some(sequence) = self.viewer_sequence().filter(|_| self.source_transport_available())
        else {
            return Ok(());
        };
        let end_frame = sequence.last_content_frame()?;
        let snapshot = self.playback_engine.snapshot();
        if self.playback_engine.sequence_id() != Some(sequence.id)
            || snapshot.position.time_base != self.playback_time_base()
            || snapshot.position.frame > end_frame
        {
            return self.seek_viewer(
                snapshot.position.frame.min(end_frame),
                TimelineSeekSource::Settled,
            );
        }
        let now = self
            .playback_timestamp_for_observation(observed_at)
            .map_err(|error| transport_action_error("authoring_timeline_binding", error))?
            .max(self.playback_engine.monotonic_high_water());
        let binding = self
            .playback_timeline_binding(end_frame)
            .map_err(|error| transport_action_error("authoring_timeline_binding", error))?;
        self.playback_engine
            .revise_timeline(binding, now)
            .map_err(|error| transport_action_error("authoring_timeline_binding", error))?;
        self.reanchor_playback_observation_projection(observed_at);
        self.capture_playback_evidence();
        Ok(())
    }

    pub(super) fn authoritative_audio_anchor(
        &self,
        engine: &PlaybackEngine,
        observed_at: MonotonicTimestamp,
        action: &str,
    ) -> mondrian_core::Result<AudioSamplePosition> {
        let sample_rate = AudioSampleRate::new(self.audio_sample_rate)
            .map_err(|error| transport_action_error(action, error))?;
        engine
            .authoritative_audio_sample_position_at(
                engine.snapshot().epoch,
                observed_at,
                sample_rate,
            )
            .map_err(|error| transport_action_error(action, error))
    }

    fn capture_playback_evidence(&mut self) {
        let observed_at = self.playback_engine.monotonic_high_water();
        self.playback_evidence_now = observed_at;
        let snapshot = self.playback_engine.snapshot();
        let demand = self.playback_engine.frame_demand();
        if let Err(error) = self.playback_evidence.observe_snapshot(observed_at, snapshot, demand) {
            tracing::warn!(%error, "rejected Playback Evidence snapshot");
        }
    }

    fn trace_playback_preview_scale_change(
        &self,
        cause: &'static str,
        before: mondrian_playback::PlaybackSnapshot,
        after: mondrian_playback::PlaybackSnapshot,
    ) {
        if before.preview_scale == after.preview_scale || !tracing::enabled!(tracing::Level::DEBUG)
        {
            return;
        }
        let evidence = self.playback_evidence_report();
        let resources = self.execution_resource_decision();
        tracing::debug!(
            cause,
            ?before,
            ?after,
            deliveries = ?evidence.deliveries,
            demand_latency = ?evidence.demand_latency,
            delivery_phase_error = ?evidence.delivery_phase_error,
            audio_underrun_frames = evidence.audio_underrun_frames,
            preview_scale_reductions = ?evidence.preview_scale_reductions,
            resource_revision = resources.revision,
            resource_pressure = ?resources.pressure,
            resource_pressure_source = ?resources.pressure_source,
            viewer_gpu_grant = ?resources.preview.viewer_gpu.grant,
            "Playback preview scale transition"
        );
    }

    fn synchronize_playback_observation_clock(&mut self, observed_at: Instant) {
        if self.is_playing() {
            let _ = self.advance_playback_clock_at(observed_at);
        }
        self.reanchor_playback_observation_projection(observed_at);
    }

    /// Return a stable bounded report for diagnostics and headless/perf Adapters.
    pub fn playback_evidence_report(&self) -> PlaybackEvidenceReport {
        self.playback_evidence.report()
    }

    /// Start one isolated headless/performance evidence run with explicit
    /// retention sized for its real execution workload.
    #[cfg(test)]
    pub(crate) fn begin_playback_evidence_run(
        &mut self,
        config: mondrian_playback::PlaybackEvidenceConfig,
    ) -> Result<(), mondrian_playback::PlaybackEvidenceError> {
        self.playback_evidence = PlaybackEvidenceCollector::new(config)?;
        self.playback_evidence_now = self.playback_engine.monotonic_high_water();
        self.capture_playback_evidence();
        Ok(())
    }

    pub fn play(&mut self) -> mondrian_core::Result<()> {
        self.play_with_sample_loop(None)
    }

    /// Start playback over a half-open timeline range. The transport and PCM
    /// source are prepared with the same projection onto the output grid.
    pub fn play_with_loop(&mut self, range: TimelineTimeRange) -> mondrian_core::Result<()> {
        if self.source_monitor().is_some() {
            self.return_to_program_at(self.current_frame(), TimelineSeekSource::Settled)?;
        }
        let rate = AudioSampleRate::new(self.audio_sample_rate)
            .map_err(|error| transport_action_error("play", error))?;
        let sample_loop = AudioSampleLoop::from_timeline(range, rate)
            .map_err(|error| transport_action_error("play", error))?;
        self.play_with_sample_loop(Some(sample_loop))
    }

    fn play_with_sample_loop(
        &mut self,
        sample_loop: Option<AudioSampleLoop>,
    ) -> mondrian_core::Result<()> {
        let observed_at = Instant::now();
        self.synchronize_playback_observation_clock(observed_at);
        self.require_transport_sequence("play")?;
        let playback_now = self.playback_engine.monotonic_high_water();
        let end_frame = self.viewer_last_content_frame()?;
        let mut frames = self.viewer_frame();
        let prior_state = self.playback_engine.snapshot().state;
        if prior_state == TransportState::Stopped {
            frames = 0;
        }
        if prior_state == TransportState::Ended || (end_frame >= 0 && frames > end_frame) {
            frames = 0;
        }
        let time_base = self.playback_time_base();
        let binding = self
            .playback_timeline_binding(end_frame)
            .map_err(|error| transport_action_error("play", error))?;
        let timeline_anchor = FramePosition::new(frames, time_base);
        let mut engine = self.playback_engine.clone();
        match sample_loop {
            Some(range) => {
                engine.play_timeline_with_loop(binding, timeline_anchor, range, playback_now)
            }
            None => engine.play_timeline(binding, timeline_anchor, playback_now),
        }
        .map_err(|error| transport_action_error("play", error))?;
        let audio_anchor = self.authoritative_audio_anchor(&engine, playback_now, "play")?;
        self.audio_playback
            .validate_anchor(audio_anchor)
            .map_err(|error| transport_action_error("play", error))?;
        let renderer = self.audio_playback_renderer("play")?;
        self.commit_audio_playback_with_loop("play", audio_anchor, renderer, engine.sample_loop())?;
        self.publish_prepared_playback(engine);
        Ok(())
    }

    /// Apply one J/L editorial shuttle command through the Playback Session.
    ///
    /// Reverse and non-1x rates deliberately clear realtime PCM. This is an
    /// explicit product policy until a qualified varispeed audio processor can
    /// preserve pitch/phase without moving work onto the device callback.
    pub fn shuttle(&mut self, direction: PlaybackShuttleDirection) -> mondrian_core::Result<()> {
        let action = match direction {
            PlaybackShuttleDirection::Reverse => "shuttle_reverse",
            PlaybackShuttleDirection::Forward => "shuttle_forward",
        };
        let observed_at = Instant::now();
        self.synchronize_playback_observation_clock(observed_at);
        self.require_transport_sequence(action)?;
        let playback_now = self.playback_engine.monotonic_high_water();
        let end_frame = self.viewer_last_content_frame()?;
        let time_base = self.playback_time_base();
        let position = FramePosition::new(self.viewer_frame().max(0), time_base);
        let binding = self
            .playback_timeline_binding(end_frame)
            .map_err(|error| transport_action_error(action, error))?;
        let mut engine = self.playback_engine.clone();
        let snapshot = engine
            .shuttle_timeline(binding, position, direction, playback_now)
            .map_err(|error| transport_action_error(action, error))?;
        let audio_anchor = self.authoritative_audio_anchor(&engine, playback_now, action)?;
        self.audio_playback
            .validate_anchor(audio_anchor)
            .map_err(|error| transport_action_error(action, error))?;
        let renderer = snapshot
            .rate
            .supports_realtime_audio()
            .then(|| self.audio_playback_renderer(action))
            .transpose()?
            .flatten();
        self.commit_audio_playback_with_loop(action, audio_anchor, renderer, engine.sample_loop())?;
        self.publish_prepared_playback(engine);
        Ok(())
    }

    fn publish_prepared_playback(&mut self, engine: PlaybackEngine) {
        self.audio_source_preparation.cancel();
        self.playback_engine = engine;
        // Source preparation can launch native workers synchronously. Only
        // elapsed time after publication belongs to this playback epoch.
        self.reanchor_playback_observation_projection(Instant::now());
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        self.capture_playback_evidence();
        self.refresh_internal_execution_resource_decision();
    }

    pub fn pause(&mut self) -> mondrian_core::Result<()> {
        let observed_at = Instant::now();
        self.synchronize_playback_observation_clock(observed_at);
        self.require_transport_sequence("pause")?;
        let playback_now = self.playback_engine.monotonic_high_water();
        let mut engine = self.playback_engine.clone();
        engine
            .pause(playback_now)
            .map_err(|error| transport_action_error("pause", error))?;
        let audio_anchor = self.authoritative_audio_anchor(&engine, playback_now, "pause")?;
        self.audio_playback
            .suspend(audio_anchor)
            .map_err(|error| transport_action_error("pause", error))?;
        self.audio_source_preparation.cancel();
        self.playback_engine = engine;
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        self.settle_preview_access_source();
        self.reanchor_playback_observation_projection(observed_at);
        self.capture_playback_evidence();
        self.refresh_internal_execution_resource_decision();
        Ok(())
    }

    /// Detach the actual installed Audio Source before selecting a different
    /// monitor. The parked transport retains coordinates, never PCM custody.
    pub(super) fn prepare_viewer_transport_switch(&mut self) -> mondrian_core::Result<()> {
        self.validate_audio_source_replacement_admission(
            "viewer_switch",
            "changing the monitored Sequence",
        )?;
        if self.is_playing() {
            self.pause()?;
        }
        let anchor = self.authoritative_audio_anchor(
            &self.playback_engine,
            self.playback_engine.monotonic_high_water(),
            "viewer_switch",
        )?;
        self.audio_source_preparation.cancel();
        self.audio_playback
            .clear_source(anchor)
            .map_err(|error| transport_action_error("viewer_switch", error))?;
        self.audio_playback_author_binding = None;
        self.native_audio_renderer = None;
        self.audio_monitoring.clear_meter();
        self.invalidate_native_audio_parameter_presentation();
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        Ok(())
    }

    pub(super) fn publish_viewer_transport_switch(&mut self, seek_source: TimelineSeekSource) {
        self.last_timeline_seek_source = seek_source;
        self.reanchor_playback_observation_projection(Instant::now());
        self.capture_playback_evidence();
        self.refresh_internal_execution_resource_decision();
    }

    pub(super) fn fail_invalidated_source_switch(&mut self, error: &mondrian_core::MondrianError) {
        let observed_at = Instant::now();
        let timestamp = self.playback_engine.monotonic_high_water();
        if let Err(pause_error) = self.playback_engine.pause(timestamp) {
            tracing::error!(%pause_error, "failed to pause invalidated source transport");
        }
        self.clear_audio_after_failed_author_refresh("source_binding_invalidated", error);
        self.reanchor_playback_observation_projection(observed_at);
        self.capture_playback_evidence();
    }

    fn validate_project_audio_handoff_admission(&self) -> mondrian_core::Result<()> {
        self.validate_audio_source_replacement_admission("project_audio_handoff", "Project handoff")
    }

    // Only explicit ProjectClose can request a SourceClosed proof for a failed
    // restart. The local generation is not a Closed or retirement permission.
    fn validate_project_audio_close_admission(&self) -> mondrian_core::Result<()> {
        let refused = self.audio_playback.native_reprepare_refused_generation();
        if let Some(generation) = refused {
            let ticket = self.playback_engine.native_audio_control_hold_ticket();
            if self.audio_playback.native_control_hold_generation() != Some(generation)
                || self.audio_playback.native_reprepare_pending_generation() != Some(generation)
                || ticket.is_some_and(|ticket| {
                    ticket.pending_generation() != generation
                        || ticket.epoch() != self.playback_engine.snapshot().epoch
                })
            {
                return Err(transport_action_error(
                    "project_audio_handoff",
                    "native author or editor work must settle before Project handoff",
                ));
            }
        }
        self.validate_audio_source_replacement_admission_for_close(
            "project_audio_handoff",
            "Project handoff",
            refused,
        )
    }

    pub(super) fn validate_audio_source_replacement_admission(
        &self,
        action: &str,
        operation: &str,
    ) -> mondrian_core::Result<()> {
        self.validate_audio_source_replacement_admission_for_close(action, operation, None)
    }

    fn validate_audio_source_replacement_admission_for_close(
        &self,
        action: &str,
        operation: &str,
        refused_close: Option<u64>,
    ) -> mondrian_core::Result<()> {
        let cleanup_complete = self.audio_playback_snapshot().state
            == mondrian_media::AudioPlaybackState::EditorCleanupCompletePaused;
        if self
            .native_audio_editor
            .as_ref()
            .is_some_and(|context| context.blocks_source_replacement())
            || self
                .native_audio_author_work
                .as_ref()
                .is_some_and(|work| work.blocks_source_replacement())
            || self
                .playback_engine
                .native_audio_control_hold_ticket()
                .is_some_and(|ticket| Some(ticket.pending_generation()) != refused_close)
            || self.audio_playback.native_author_state_entry_target().is_some()
            || self
                .audio_playback
                .native_reprepare_pending_generation()
                .is_some_and(|generation| Some(generation) != refused_close)
            || (!cleanup_complete
                && (self
                    .audio_playback
                    .native_control_hold_generation()
                    .is_some_and(|generation| Some(generation) != refused_close)
                    || self.audio_playback.native_editor_cleanup_target().is_some()))
        {
            return Err(transport_action_error(
                action,
                format!("native author or editor work must settle before {operation}"),
            ));
        }
        Ok(())
    }

    /// Open already detached the old Source before entering its persistence
    /// barrier. Cancellation verifies that boundary without submitting another
    /// stop to Media, which the enclosing App shutdown may already have sealed.
    pub(super) fn validate_project_audio_detached(&self) -> mondrian_core::Result<()> {
        self.validate_project_audio_handoff_admission()?;
        if self.audio_playback.native_editor_source_available() {
            return Err(transport_action_error(
                "project_audio_handoff",
                "requested Project Open regained an audio Source",
            ));
        }
        Ok(())
    }

    /// Keep processing the original owner while its editor and final author
    /// events settle. No Project Source close has been admitted yet.
    pub(super) fn poll_native_editor_before_project_close(
        &mut self,
        editor: &mut super::native_audio_editor::ProjectNativeEditorClose,
    ) -> mondrian_core::Result<bool> {
        self.pump_audio_output_with_clock_commit(AudioOutputClockCommit::Hold)?;
        if self.advance_project_native_editor_close(editor)? {
            return Ok(false);
        }
        Ok(self.validate_project_audio_close_admission().is_ok())
    }

    /// Drive the ordinary idle author transaction after the serial close
    /// proof found pending callbacks. A queued poll must complete before the
    /// next Suspend, which would otherwise cancel that very observation.
    pub(super) fn poll_project_close_author_drain(
        &mut self,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
        poll_queued: &mut bool,
    ) -> mondrian_core::Result<bool> {
        *poll_queued |= self.source_close_author_poll_in_flight(ticket)?;
        self.pump_audio_output_with_clock_commit(AudioOutputClockCommit::Hold)?;
        let in_flight = self.source_close_author_poll_in_flight(ticket)?;
        *poll_queued |= in_flight;
        Ok(*poll_queued && !in_flight && self.validate_project_audio_close_admission().is_ok())
    }

    fn source_close_author_poll_in_flight(
        &self,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
    ) -> mondrian_core::Result<bool> {
        let AppAudioPlayback::Available(playback) = &self.audio_playback else {
            return Err(transport_action_error(
                "project_audio_handoff",
                "audio owner unavailable",
            ));
        };
        playback
            .source_close_author_poll_in_flight(ticket)
            .map_err(|error| transport_action_error("project_audio_handoff", error))
    }

    /// Submit one close validation behind earlier work on Media's serial queue.
    /// Keep the actual Source installed until that queue proves Closed.
    pub(super) fn begin_project_audio_close(
        &mut self,
    ) -> mondrian_core::Result<Option<mondrian_media::AudioPcmSourceCloseTicket>> {
        self.validate_project_audio_close_admission()?;
        if !self.audio_playback.native_editor_source_available() {
            self.prepare_project_audio_handoff()?;
            return Ok(None);
        }
        let renderer = self.project_audio_handoff_renderer()?;
        let observed_at = Instant::now();
        self.synchronize_playback_observation_clock(observed_at);
        let playback_now = self.playback_engine.monotonic_high_water();
        let mut engine = self.playback_engine.clone();
        engine
            .stop(playback_now)
            .map_err(|error| transport_action_error("project_audio_handoff", error))?;
        let anchor =
            self.authoritative_audio_anchor(&engine, playback_now, "project_audio_handoff")?;
        // request_source_close owns the one Suspend. Calling stop() here would
        // cancel that request's generation a second time.
        let ticket = self
            .audio_playback
            .request_source_close(&renderer, anchor)
            .map_err(|error| transport_action_error("project_audio_handoff", error))?;
        drop(renderer);
        self.audio_source_preparation.cancel();
        self.playback_engine = engine;
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        self.settle_preview_access_source();
        self.reanchor_playback_observation_projection(observed_at);
        self.capture_playback_evidence();
        self.refresh_internal_execution_resource_decision();
        Ok(Some(ticket))
    }

    pub(super) fn project_audio_source_is_current(&self) -> bool {
        self.native_audio_renderer.as_ref().is_some_and(|renderer| {
            let erased: std::sync::Weak<dyn AudioPcmRenderer> = renderer.clone();
            self.audio_playback.matches_source_weak(&erased)
        })
    }

    fn project_audio_handoff_renderer(&self) -> mondrian_core::Result<Arc<dyn AudioPcmRenderer>> {
        if self.active_sequence().is_none() {
            return Err(transport_action_error(
                "project_audio_handoff",
                "installed audio Source has no active Sequence",
            ));
        }
        let renderer = self
            .native_audio_renderer
            .as_ref()
            .filter(|renderer| renderer.strong_count() != 0)
            .ok_or_else(|| {
                transport_action_error(
                    "project_audio_handoff",
                    "installed audio Source has no current Timeline Runtime",
                )
            })?;
        let erased: std::sync::Weak<dyn AudioPcmRenderer> = renderer.clone();
        if !self.audio_playback.matches_source_weak(&erased) {
            return Err(transport_action_error(
                "project_audio_handoff",
                "Timeline Runtime is not the installed audio Source",
            ));
        }
        // The actual Media slot now proves a strong owner of this exact weak
        // allocation. A stale alias is never upgraded on the caller, where it
        // could race the retirement worker and become the final native owner.
        renderer
            .upgrade()
            .map(|renderer| renderer as Arc<dyn AudioPcmRenderer>)
            .ok_or_else(|| {
                transport_action_error(
                    "project_audio_handoff",
                    "installed audio Source has no current Timeline Runtime",
                )
            })
    }

    /// Deliver original completions, without admitting another Idle warmup or
    /// committing a device clock. Media gates new work while this ticket lives.
    pub(super) fn poll_project_audio_close_queue(&mut self) -> mondrian_core::Result<()> {
        let anchor = self.authoritative_audio_anchor(
            &self.playback_engine,
            self.playback_engine.monotonic_high_water(),
            "project_audio_handoff",
        )?;
        let poll = self
            .audio_playback
            .poll(AudioPlaybackMode::Idle, anchor)
            .map_err(|error| transport_action_error("project_audio_handoff", error))?;
        for event in poll.events {
            if matches!(
                event,
                AudioPlaybackEvent::NativeAuthorProposalObserved { .. }
            ) {
                // The original Runtime retains this proposal for redelivery.
                // Close must observe its refusal, never install/Ack the prefix
                // as a side effect of draining a preceding completion.
                continue;
            }
            self.handle_audio_playback_event(event, Instant::now())?;
        }
        Ok(())
    }

    pub(super) fn finish_project_audio_close(
        &mut self,
        ticket: &mondrian_media::AudioPcmSourceCloseTicket,
    ) -> mondrian_core::Result<()> {
        self.validate_project_audio_close_admission()?;
        // Recheck the current Timeline alias as well as Media's full claim.
        // Do not retain this temporary Arc across the original retirement.
        drop(self.project_audio_handoff_renderer()?);
        let anchor = self.authoritative_audio_anchor(
            &self.playback_engine,
            self.playback_engine.monotonic_high_water(),
            "project_audio_handoff",
        )?;
        self.audio_playback
            .finish_source_close(ticket, anchor)
            .map_err(|error| transport_action_error("project_audio_handoff", error))?;
        self.native_audio_renderer = None;
        self.audio_playback_author_binding = None;
        self.audio_monitoring.clear_meter();
        self.native_audio_editor = None;
        self.native_audio_author_work = None;
        Ok(())
    }

    /// Terminate the current Project's audio domain before persistence admission
    /// retires. Known author/editor obligations refuse before transport changes.
    /// The original Media clear revokes old claims and retires owners on its own
    /// queue; it leaves Playback reusable and does not certify native OS exit.
    pub(super) fn prepare_project_audio_handoff(&mut self) -> mondrian_core::Result<()> {
        if self.source_monitor().is_some() {
            self.return_to_program_at(self.current_frame(), TimelineSeekSource::Settled)?;
        }
        self.validate_project_audio_handoff_admission()?;
        let has_source = self.audio_playback.native_editor_source_available();
        if has_source {
            let renderer = self.project_audio_handoff_renderer()?;
            let verification = renderer.validate_native_author_source_closed(
                &mondrian_core::ExecutionCancellationToken::new(),
            )?;
            if verification != mondrian_media::AudioPcmSourceCloseVerification::Closed {
                return Err(transport_action_error(
                    "project_audio_handoff",
                    "native author callbacks remain pending",
                ));
            }
        }
        // Cancelled cold Open has no old Sequence or Source. A real Project,
        // including video-only/AudioUnavailable, still uses the original stop.
        if self.active_sequence().is_some() {
            self.stop()?;
            if has_source {
                let anchor = self.authoritative_audio_anchor(
                    &self.playback_engine,
                    self.playback_engine.monotonic_high_water(),
                    "project_audio_handoff",
                )?;
                self.audio_playback
                    .clear_source(anchor)
                    .map_err(|error| transport_action_error("project_audio_handoff", error))?;
            }
        }
        self.native_audio_renderer = None;
        self.audio_playback_author_binding = None;
        self.audio_monitoring.clear_meter();
        self.native_audio_editor = None;
        self.native_audio_author_work = None;
        Ok(())
    }

    pub fn stop(&mut self) -> mondrian_core::Result<()> {
        if self.source_monitor().is_some() {
            self.return_to_program_at(self.current_frame(), TimelineSeekSource::Settled)?;
        }
        let observed_at = Instant::now();
        self.synchronize_playback_observation_clock(observed_at);
        self.require_transport_sequence("stop")?;
        let playback_now = self.playback_engine.monotonic_high_water();
        let mut engine = self.playback_engine.clone();
        engine
            .stop(playback_now)
            .map_err(|error| transport_action_error("stop", error))?;
        let audio_anchor = self.authoritative_audio_anchor(&engine, playback_now, "stop")?;
        self.audio_playback
            .suspend(audio_anchor)
            .map_err(|error| transport_action_error("stop", error))?;
        self.audio_source_preparation.cancel();
        self.playback_engine = engine;
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        self.settle_preview_access_source();
        self.reanchor_playback_observation_projection(observed_at);
        self.capture_playback_evidence();
        self.refresh_internal_execution_resource_decision();
        Ok(())
    }

    pub fn seek(&mut self, frame: i64) -> mondrian_core::Result<()> {
        self.seek_with_source(frame, TimelineSeekSource::Settled)
    }

    /// Whether one typed Timeline seek has a valid active Sequence coordinate.
    pub fn can_seek_from_product_action(&self, payload: TimelineSeekPayload) -> bool {
        self.active_sequence().is_some_and(|sequence| {
            lower_nearest_sequence_frame(sequence, payload.position, "timeline_seek").is_ok()
        })
    }

    /// Lower one externally gridded Timeline seek exactly once, then enter the
    /// Playback-owned transport Interface.
    pub fn seek_from_product_action(
        &mut self,
        payload: TimelineSeekPayload,
    ) -> mondrian_core::Result<()> {
        let frame = {
            let sequence = self
                .active_sequence()
                .ok_or_else(|| transport_action_error("seek", "there is no active Sequence"))?;
            lower_nearest_sequence_frame(sequence, payload.position, "timeline_seek")?
        };
        self.seek_with_source(frame, payload.source)
    }

    pub(crate) fn settle_preview_access_source(&mut self) {
        self.last_timeline_seek_source = TimelineSeekSource::Settled;
    }

    pub fn seek_with_source(
        &mut self,
        frame: i64,
        source: TimelineSeekSource,
    ) -> mondrian_core::Result<()> {
        if self.source_monitor().is_some() {
            return self.return_to_program_at(frame, source);
        }
        self.seek_viewer(frame, source)
    }

    pub(super) fn seek_viewer(
        &mut self,
        frame: i64,
        source: TimelineSeekSource,
    ) -> mondrian_core::Result<()> {
        self.require_transport_sequence("seek")?;
        if frame < 0 {
            return Err(transport_action_error(
                "seek",
                "timeline frame must be non-negative",
            ));
        }
        // This branch retires only PCM/output for the actual retained Source.
        // Validate its identity before touching either observation or transport
        // clocks; a stale Weak must never fall back to a cold renderer.
        let retained_restart = if self.audio_playback.has_retained_native_reprepare() {
            let sequence = self.viewer_sequence().expect("checked transport Sequence").id;
            let _source = self.retained_native_reprepare_source("seek", sequence)?;
            let generation = self
                .audio_playback
                .native_reprepare_pending_generation()
                .ok_or_else(|| transport_action_error("seek", "native restart is unavailable"))?;
            let next = generation.checked_add(1).ok_or_else(|| {
                transport_action_error("seek", "native restart generation overflowed")
            })?;
            Some((generation, next))
        } else {
            None
        };
        let observed_at = Instant::now();
        let playback_now = if retained_restart.is_some() {
            // A seek during HOLD has its own Engine target, never the old frozen
            // callback's phase. Keep failed candidate admission non-mutating.
            self.playback_timestamp_for_observation(observed_at)
                .map_err(|error| transport_action_error("seek", error))?
                .max(self.playback_engine.monotonic_high_water())
        } else {
            self.synchronize_playback_observation_clock(observed_at);
            self.playback_engine.monotonic_high_water()
        };
        let was_running = self.is_playing();
        let realtime_audio = self.playback_engine.snapshot().rate.supports_realtime_audio();
        let retained_source = if was_running && realtime_audio && retained_restart.is_none() {
            self.viewer_sequence()
                .and_then(|sequence| self.retained_native_author_state_entry_source(sequence.id))
        } else {
            None
        };
        let prepare_in_background = retained_restart.is_none()
            && was_running
            && realtime_audio
            && retained_source.is_none()
            && (self.audio_source_preparation.is_pending()
                || self.audio_playback_snapshot().output.is_some_and(|output| output.active));
        let end_frame = self.viewer_last_content_frame()?;
        let time_base = self.playback_time_base();
        let binding = self
            .playback_timeline_binding(end_frame)
            .map_err(|error| transport_action_error("seek", error))?;
        let timeline_anchor = FramePosition::new(frame, time_base);
        let retarget = if prepare_in_background {
            match self.audio_source_preparation.binding.as_ref() {
                Some(pending)
                    if pending.target.epoch() == self.playback_engine.snapshot().epoch =>
                {
                    pending.matches(self)?
                }
                _ => false,
            }
        } else {
            false
        };
        let request = if prepare_in_background && !retarget {
            let sequence = self.viewer_sequence().expect("checked transport Sequence");
            self.capture_timeline_audio_preparation("seek", sequence)?
        } else {
            None
        };
        let mut engine = self.playback_engine.clone();
        if retarget || request.is_some() {
            engine.seek_timeline_awaiting_audio_source(binding, timeline_anchor, playback_now)
        } else {
            engine.seek_timeline(binding, timeline_anchor, playback_now)
        }
        .map_err(|error| transport_action_error("seek", error))?;
        let audio_anchor = self.authoritative_audio_anchor(&engine, playback_now, "seek")?;
        self.audio_playback
            .validate_anchor(audio_anchor)
            .map_err(|error| transport_action_error("seek", error))?;
        if let Some((generation, next)) = retained_restart {
            // Finish all fallible Engine work before Media retires PCM. The
            // actual work/provider retains its original admission generation.
            if was_running {
                engine
                    .hold_for_native_audio_control(next, None, playback_now)
                    .map_err(|error| transport_action_error("seek", error))?;
            }
            if !self
                .audio_playback
                .seek_native_reprepare(generation, audio_anchor)
                .map_err(|error| transport_action_error("seek", error))?
            {
                return Err(transport_action_error(
                    "seek",
                    "retained native restart no longer accepts a seek",
                ));
            }
        } else if retarget {
            self.audio_playback
                .suspend(audio_anchor)
                .map_err(|error| transport_action_error("seek", error))?;
            self.audio_source_preparation
                .retarget_seek(engine.snapshot().epoch, audio_anchor);
        } else if let Some(request) = request {
            let binding = AudioPreparationBinding::new(
                &request,
                AudioPreparationTarget::Seek {
                    epoch: engine.snapshot().epoch,
                    anchor: audio_anchor,
                },
            )?;
            self.audio_source_preparation.start()?;
            self.audio_playback
                .suspend(audio_anchor)
                .map_err(|error| transport_action_error("seek", error))?;
            self.audio_source_preparation.submit(binding, request);
        } else if was_running {
            let renderer = match retained_source {
                Some(retained) if realtime_audio => Ok(Some(retained)),
                _ if realtime_audio => self.audio_playback_renderer("seek"),
                _ => Ok(None),
            };
            self.commit_audio_playback_with_loop(
                "seek",
                audio_anchor,
                renderer?,
                engine.sample_loop(),
            )?;
        } else {
            self.audio_playback
                .suspend(audio_anchor)
                .map_err(|error| transport_action_error("seek", error))?;
        }
        if self
            .audio_source_preparation
            .binding
            .as_ref()
            .is_some_and(|pending| pending.target.epoch() != engine.snapshot().epoch)
        {
            self.audio_source_preparation.cancel();
        }
        self.playback_engine = engine;
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        self.last_timeline_seek_source = source;
        self.reanchor_playback_observation_projection(observed_at);
        let seek_kind = match source {
            TimelineSeekSource::PointerDrag => PlaybackSeekKind::Warm,
            TimelineSeekSource::Settled => PlaybackSeekKind::Accurate,
        };
        if let Err(error) = self.playback_evidence.begin_seek(
            playback_now,
            self.playback_engine.snapshot().epoch,
            seek_kind,
        ) {
            tracing::warn!(%error, "rejected Playback Evidence seek start");
        }
        self.capture_playback_evidence();
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_playback_frame_running(&mut self, frame: i64) {
        let frame = frame.max(0);
        let end_frame = self.last_content_frame().map_or(frame, |end| end.max(frame));
        let time_base = self.playback_time_base();
        let binding = match self.playback_timeline_binding(end_frame) {
            Ok(binding) => binding,
            Err(error) => {
                tracing::error!(%error, "failed to bind simulated Playback Session timeline");
                return;
            }
        };
        if let Err(error) = self.playback_engine.play_timeline(
            binding,
            FramePosition::new(frame, time_base),
            self.playback_engine.monotonic_high_water(),
        ) {
            tracing::error!(%error, "failed to start simulated Playback Session");
        }
    }

    fn poll_seek_audio_preparation(&mut self, observed_at: Instant) -> mondrian_core::Result<()> {
        let Some(binding) = self.audio_source_preparation.binding.as_ref() else {
            return Ok(());
        };
        let AudioPreparationTarget::Seek { epoch, anchor } = binding.target else {
            return Ok(());
        };
        let transport = self.playback_engine.snapshot();
        if transport.epoch != epoch || transport.state != TransportState::Priming {
            self.audio_source_preparation.cancel();
            return Ok(());
        }
        if self.pending_project_close.is_some() || !self.audio_source_preparation.ready() {
            return Ok(());
        }
        let matches = binding.matches(self);
        let mut engine = self.playback_engine.clone();
        let now = self
            .playback_timestamp_for_observation(observed_at)
            .map_err(|error| transport_action_error("seek", error))?
            .max(engine.monotonic_high_water());
        let replacement = (|| {
            if !matches? {
                // Reissue through the normal Seek admission so no old
                // preparation can satisfy the new graph or transport epoch.
                return self
                    .seek_with_source(transport.position.frame, self.last_timeline_seek_source);
            }
            if !engine
                .audio_source_prepared(epoch, now)
                .map_err(|error| transport_action_error("seek", error))?
            {
                return Err(transport_action_error(
                    "seek",
                    "audio preparation epoch is no longer pending",
                ));
            }
            let (source, author) = self
                .audio_source_preparation
                .take()
                .expect("the current result remains owned until consumption")?;
            self.install_audio_playback(
                "seek",
                anchor,
                source,
                Some(author),
                engine.sample_loop(),
            )?;
            self.playback_engine = engine;
            self.reanchor_playback_observation_projection(observed_at);
            self.capture_playback_evidence();
            Ok(())
        })();
        if let Err(error) = &replacement {
            self.audio_source_preparation.cancel();
            self.playback_engine
                .pause(now)
                .map_err(|error| transport_action_error("seek", error))?;
            self.reanchor_playback_observation_projection(observed_at);
            self.capture_playback_evidence();
            self.set_status_hint(
                AppMessage::new("status-audio-prepare-failed")
                    .with_text("error", error.to_string()),
                true,
            );
        }
        replacement
    }

    fn poll_author_audio_preparation(
        &mut self,
        epoch: mondrian_playback::PlaybackEpoch,
        media_generation: u64,
        observed_at: Instant,
    ) {
        const ACTION: &str = "audio_author_reconcile";
        if !self.is_playing() || self.audio_playback.native_reprepare_refused_generation().is_some()
        {
            self.audio_source_preparation.cancel();
            return;
        }
        if self.pending_project_close.is_some()
            || self
                .validate_audio_source_replacement_admission(ACTION, "audio Source replacement")
                .is_err()
        {
            // An admitted native control keeps its original Media ownership
            // until it settles. A background result cannot revoke that hold.
            return;
        }
        let current = self.playback_engine.snapshot();
        if epoch != current.epoch || media_generation != self.audio_playback_snapshot().generation {
            self.audio_source_preparation.cancel();
            self.reconcile_audio_after_authoring_commit();
            return;
        }
        if !self.audio_source_preparation.ready() {
            return;
        }
        let replacement = (|| {
            let binding = self
                .audio_source_preparation
                .binding
                .as_ref()
                .expect("ready preparation retains its binding");
            if !binding.matches(self)? {
                self.audio_source_preparation.cancel();
                self.reconcile_audio_after_authoring_commit();
                return Ok(());
            }
            // The outgoing Source kept playing while the worker prepared.
            // Choose the cutover phase now under the original transport clock.
            let now = self
                .playback_timestamp_for_observation(observed_at)
                .map_err(|error| transport_action_error(ACTION, error))?
                .max(self.playback_engine.monotonic_high_water());
            let anchor = self.authoritative_audio_anchor(&self.playback_engine, now, ACTION)?;
            let (source, author) = self
                .audio_source_preparation
                .take()
                .expect("only App consumes the current prepared Source")?;
            self.install_audio_playback(
                ACTION,
                anchor,
                source,
                Some(author),
                self.playback_engine.sample_loop(),
            )
        })();
        if let Err(error) = replacement {
            self.audio_source_preparation.cancel();
            self.clear_audio_after_failed_author_refresh(ACTION, &error);
        }
    }

    pub fn pump_audio_output(&mut self) -> mondrian_core::Result<()> {
        self.pump_audio_output_with_clock_commit(AudioOutputClockCommit::Observe)
    }

    /// Fill the physical audio render queue while retaining the current
    /// transport coordinate. Headless AV validation uses this while the exact
    /// current picture is still resolving, then submits the audio-clock
    /// observation only after that picture has physical Ready evidence.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn pump_audio_output_without_clock_commit(&mut self) -> mondrian_core::Result<()> {
        self.pump_audio_output_with_clock_commit(AudioOutputClockCommit::Hold)
    }

    #[cfg(test)]
    pub(in crate::app) fn pump_audio_output_without_clock_commit_observed(
        &mut self,
        observer: &mut impl FnMut(&AppState, &AudioPlaybackEvent),
    ) -> mondrian_core::Result<()> {
        self.pump_audio_output_with_observer_clock(
            AudioOutputClockCommit::Hold,
            &mut Instant::now,
            observer,
        )
    }

    fn pump_audio_output_with_clock_commit(
        &mut self,
        clock_commit: AudioOutputClockCommit,
    ) -> mondrian_core::Result<()> {
        self.pump_audio_output_with_observer_clock(clock_commit, &mut Instant::now, &mut |_, _| {})
    }

    /// Functional software-output tests supply observation time explicitly.
    /// This changes no production clock, callback counter, deadline or authority.
    #[cfg(test)]
    pub(in crate::app) fn pump_audio_output_clocked_for_test(
        &mut self,
        clock: &mut impl FnMut() -> Instant,
        observer: &mut impl FnMut(&AppState, &AudioPlaybackEvent),
    ) -> mondrian_core::Result<()> {
        self.pump_audio_output_with_observer_clock(AudioOutputClockCommit::Observe, clock, observer)
    }

    fn pump_audio_output_with_observer_clock(
        &mut self,
        clock_commit: AudioOutputClockCommit,
        clock: &mut impl FnMut() -> Instant,
        observer: &mut impl FnMut(&AppState, &AudioPlaybackEvent),
    ) -> mondrian_core::Result<()> {
        self.poll_audio_idle_warmup();
        if let Some(target) =
            self.audio_source_preparation.binding.as_ref().map(|binding| binding.target)
        {
            match target {
                AudioPreparationTarget::Seek { .. } => self.poll_seek_audio_preparation(clock())?,
                AudioPreparationTarget::Authoring { epoch, media_generation } => {
                    self.poll_author_audio_preparation(epoch, media_generation, clock());
                }
            }
        }
        let preparing = self.audio_source_preparation.is_pending_seek();
        let mode = if preparing {
            AudioPlaybackMode::AwaitingSource
        } else {
            self.audio_playback_mode()
        };
        let poll_started_at = clock();
        if !preparing {
            self.schedule_live_audio_port_names(poll_started_at);
        }
        let poll_timestamp = self
            .playback_timestamp_for_observation(poll_started_at)
            .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
            .map_err(|error| transport_action_error("pump_audio_output", error))?;
        let audio_anchor = self.authoritative_audio_anchor(
            &self.playback_engine,
            poll_timestamp,
            "pump_audio_output",
        )?;
        let poll = self
            .audio_playback
            .poll(mode, audio_anchor)
            .map_err(|error| transport_action_error("pump_audio_output", error))?;
        for event in poll.events {
            observer(self, &event);
            self.handle_audio_playback_event(event, clock())?;
        }
        self.retry_native_audio_terminal_author(&mut *clock)?;
        if self.audio_playback.native_reprepare_pending_generation()
            == Some(poll.snapshot.generation)
            && self.is_playing()
            && self
                .playback_engine
                .native_audio_control_hold_ticket()
                .is_none_or(|ticket| ticket.pending_generation() != poll.snapshot.generation)
        {
            let now = self.playback_engine.monotonic_high_water().max(poll_timestamp);
            self.playback_engine
                .hold_for_native_audio_control(poll.snapshot.generation, None, now)
                .map_err(|error| transport_action_error("native_audio_hold_pending", error))?;
        }
        if mode == AudioPlaybackMode::Idle {
            self.request_audio_idle_warmup();
            return Ok(());
        }
        self.audio_idle_warmup.set_automatic_policy_enabled(false);
        self.audio_idle_warmup.set_dispatch_enabled(false);
        if clock_commit == AudioOutputClockCommit::Observe {
            // A native author commit can advance the Playback anchor while
            // applying this poll's events. Read the output under the resulting
            // Media authority before offering a clock sample to Playback.
            let audio =
                if poll.snapshot.output.is_some_and(|output| {
                    output.captured_at < self.playback_observation_instant_anchor
                }) {
                    self.audio_playback_snapshot()
                } else {
                    poll.snapshot
                };
            self.observe_audio_output_clock(audio, clock())?;
        }
        Ok(())
    }

    fn native_pending_clock_observation(
        &self,
        output: Option<RealtimeAudioOutputSnapshot>,
        anchor: Option<AudioSamplePosition>,
        quiesced: bool,
    ) -> mondrian_core::Result<Option<AudioDeviceClockObservation>> {
        let (Some(output), Some(anchor)) = (output, anchor) else {
            return Ok(None);
        };
        let observed_at = self
            .playback_timestamp_for_observation(output.captured_at)
            .map_err(|error| transport_action_error("native_audio_hold_observation", error))?;
        audio_device_clock_observation(
            output,
            self.playback_engine.snapshot().epoch,
            observed_at,
            true,
            anchor,
            false,
            quiesced,
        )
        .map(|observation| {
            (observation.state == AudioDeviceClockState::Running).then_some(observation)
        })
        .map_err(|error| transport_action_error("native_audio_hold_observation", error))
    }

    fn handle_audio_playback_event(
        &mut self,
        event: AudioPlaybackEvent,
        handled_at: Instant,
    ) -> mondrian_core::Result<()> {
        match event {
            AudioPlaybackEvent::DeviceOpened { stream_generation, evidence } => {
                tracing::info!(
                    stream_generation,
                    host = %evidence.host_name,
                    device = ?evidence.device_name,
                    sample_rate = evidence.contract.sample_rate,
                    channels = evidence.contract.channels(),
                    sample_format = ?evidence.contract.sample_format,
                    channel_semantics = ?evidence.contract.channel_semantics,
                    "audio output stream opened; starting preroll"
                );
                Ok(())
            }
            AudioPlaybackEvent::DeviceLost { reason, final_output, final_media_anchor } => {
                tracing::warn!(
                    stream_generation = final_output.stream_generation,
                    ?reason,
                    "audio output stream lost; using Synthetic Clock Master"
                );
                if let Some(final_media_anchor) = final_media_anchor {
                    self.observe_final_audio_clock_before_recovery(
                        final_output,
                        final_media_anchor,
                        handled_at,
                    )
                } else {
                    self.handoff_audio_device_to_synthetic("audio_device_lost", handled_at)
                }
            }
            AudioPlaybackEvent::DeviceOpenFailed { retry_after, failure } => {
                tracing::debug!(
                    ?retry_after,
                    code = ?failure.code,
                    requested_sample_rate = failure.requested_sample_rate,
                    requested_layout = %failure.requested_layout,
                    candidates = ?failure.candidates,
                    detail = %failure.detail,
                    "audio output open failed; retry scheduled"
                );
                Ok(())
            }
            AudioPlaybackEvent::DeviceWorkerStartFailed { reason } => {
                self.handoff_audio_device_to_synthetic(
                    "audio_device_worker_start_failed",
                    handled_at,
                )?;
                Err(transport_action_error(
                    "pump_audio_output",
                    format!("audio device worker failed to start: {reason}"),
                ))
            }
            AudioPlaybackEvent::DeviceWorkerStoppedUnexpectedly { reason } => {
                self.handoff_audio_device_to_synthetic("audio_device_worker_stopped", handled_at)?;
                Err(transport_action_error(
                    "pump_audio_output",
                    format!("audio device worker stopped unexpectedly: {reason}"),
                ))
            }
            AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly { reason } => {
                let unavailable_reason =
                    format!("audio render worker stopped unexpectedly: {reason}");
                #[cfg(any(test, feature = "validation"))]
                self.absorb_audio_endurance_failures();
                let unavailable = AppAudioPlayback::Unavailable {
                    sample_rate: self.audio_sample_rate,
                    reason: unavailable_reason.clone(),
                };
                drop(std::mem::replace(&mut self.audio_playback, unavailable));
                self.handoff_audio_device_to_synthetic("audio_render_worker_stopped", handled_at)?;
                Err(transport_action_error(
                    "pump_audio_output",
                    unavailable_reason,
                ))
            }
            AudioPlaybackEvent::RenderSubstitutedWithSilence {
                generation,
                start_sample,
                reason,
            } => {
                tracing::warn!(
                    generation,
                    start_sample,
                    %reason,
                    "audio render window replaced with exact-duration silence"
                );
                Ok(())
            }
            AudioPlaybackEvent::RenderGenerationInvalidated {
                failed_generation,
                restart_generation,
                failed_start_sample,
                restart_anchor,
                final_output,
                final_media_anchor,
                reason,
                disposition,
            } => {
                if let (Some(final_output), Some(final_media_anchor)) =
                    (final_output, final_media_anchor)
                {
                    self.observe_final_audio_clock_before_recovery(
                        final_output,
                        final_media_anchor,
                        handled_at,
                    )?;
                } else {
                    self.handoff_audio_device_to_synthetic(
                        "audio_render_generation_invalidated",
                        handled_at,
                    )?;
                }
                tracing::warn!(
                    failed_generation,
                    restart_generation,
                    failed_start_sample,
                    restart_sample = restart_anchor.sample(),
                    ?disposition,
                    %reason,
                    "stateful audio render generation invalidated; using Synthetic Clock Master"
                );
                Ok(())
            }
            AudioPlaybackEvent::NativeReprepareRequired {
                previous_generation,
                pending_generation,
                start_sample,
                restart_anchor,
                final_output,
                final_media_anchor,
                notice,
            } => {
                // Queued notices can outlive a seek, fatal renderer loss or
                // explicit source replacement. The actual retained Media
                // generation is authority, never the notice's diagnostic ID.
                if !self.is_playing()
                    || self.audio_playback.native_reprepare_pending_generation()
                        != Some(pending_generation)
                {
                    return Ok(());
                }
                let now = self
                    .playback_timestamp_for_observation(handled_at)
                    .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
                    .map_err(|error| transport_action_error("native_audio_hold", error))?;
                let observation = match self.native_pending_clock_observation(
                    final_output,
                    final_media_anchor,
                    false,
                ) {
                    Ok(observation) => observation,
                    Err(error) => {
                        tracing::warn!(%error, "unusable provisional native-retirement clock evidence; keeping accepted phase");
                        None
                    }
                };
                if let Err(error) = self.playback_engine.hold_for_native_audio_control(
                    pending_generation,
                    observation,
                    now,
                ) {
                    tracing::warn!(%error, "provisional native-retirement sample arithmetic rejected; retaining accepted phase");
                    self.playback_engine
                        .hold_for_native_audio_control(pending_generation, None, now)
                        .map_err(|error| transport_action_error("native_audio_hold", error))?;
                }
                tracing::info!(previous_generation, pending_generation, start_sample,
                    restart_sample = restart_anchor.sample(), ?notice,
                    "native audio retained pending canonical reprepare; authoritative transport held");
                Ok(())
            }
            AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                pending_generation,
                final_output,
                final_media_anchor,
            } => {
                if self.audio_playback.native_reprepare_pending_generation()
                    != Some(pending_generation)
                {
                    return Ok(());
                }
                let now = self
                    .playback_timestamp_for_observation(handled_at)
                    .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
                    .map_err(|error| transport_action_error("native_audio_hold_final", error))?;
                let finalized = if self.is_playing() {
                    let ticket = self
                        .playback_engine
                        .hold_for_native_audio_control(pending_generation, None, now)
                        .map_err(|error| {
                            transport_action_error("native_audio_hold_final", error)
                        })?;
                    let observation = match self.native_pending_clock_observation(
                        final_output,
                        final_media_anchor,
                        true,
                    ) {
                        Ok(observation) => observation,
                        Err(error) => {
                            tracing::warn!(%error, "unusable final native-retirement clock evidence; keeping accepted phase");
                            None
                        }
                    };
                    let finalized = match self.playback_engine.finalize_native_audio_control_hold(
                        ticket,
                        observation,
                        now,
                    ) {
                        Ok(finalized) => finalized,
                        Err(error) => {
                            tracing::warn!(%error, "final native-retirement sample arithmetic rejected; retaining accepted phase");
                            false
                        }
                    };
                    // The exact output token is acknowledged even if its clock
                    // snapshot cannot refine the accepted phase. Retain that phase
                    // and stop retirement polling; this remains a blocked hold.
                    finalized
                        || self
                            .playback_engine
                            .finalize_native_audio_control_hold(ticket, None, now)
                            .map_err(|error| {
                                transport_action_error("native_audio_hold_final", error)
                            })?
                } else {
                    // The actual Media ack still owns token/old-PCM proof. Pause
                    // grants neither quiescence nor clock advancement; never
                    // discard this one-shot event merely because transport paused.
                    true
                };
                if finalized {
                    let anchor = self.authoritative_audio_anchor(
                        &self.playback_engine,
                        now,
                        "native_audio_hold_final",
                    )?;
                    if self
                        .audio_playback
                        .finalize_native_control_anchor(pending_generation, anchor)
                        .map_err(|error| transport_action_error("native_audio_hold_final", error))?
                    {
                        if self.audio_playback.native_reprepare_refused_generation()
                            == Some(pending_generation)
                        {
                            return Ok(());
                        }
                        self.advance_native_reprepare_product(pending_generation)?;
                        self.finish_native_reprepare_product(pending_generation, handled_at)?;
                    }
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeReprepareObserved { generation, status, .. } => {
                if matches!(
                    status,
                    mondrian_media::AudioPcmNativeReprepareStatus::Settled { .. }
                ) {
                    self.invalidate_native_audio_parameter_presentation();
                    self.finish_native_reprepare_product(generation, handled_at)?;
                } else {
                    tracing::warn!(?status, "native restart remains held after service refusal");
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeEditorObserved {
                renderer_id,
                generation,
                intent,
                outcome,
            } => {
                use mondrian_core::{
                    NativeAudioEditorControlIntent as Intent,
                    NativeAudioEditorControlOutcome as Outcome,
                };
                let may_unblock_restart = !matches!(intent, Intent::Close { .. })
                    || matches!(outcome, Outcome::Closed { .. });
                self.observe_native_audio_editor_product(renderer_id, generation, intent, outcome)?;
                if may_unblock_restart {
                    self.advance_native_reprepare_product(generation)?;
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeAuthorHandoffObserved {
                generation,
                proposal,
                status,
                ..
            } => {
                if self.audio_playback_snapshot().generation != generation {
                    return Ok(());
                }
                let state_entry = match &status {
                    mondrian_media::AudioPcmNativeAuthorHandoffStatus::Acknowledged {
                        target,
                        continuity:
                            mondrian_media::AudioPcmNativeAuthorHandoffContinuity::StateEntryRequired,
                    } => Some(**target),
                    _ => None,
                };
                let acknowledged = self.observe_native_audio_author_handoff(*proposal, status)?;
                if acknowledged
                    && self
                        .native_audio_author_work
                        .as_ref()
                        .zip(self.native_audio_renderer.as_ref())
                        .is_some_and(|(work, source)| {
                            work.snapshot_current_for_source(source, &self.audio_playback)
                        })
                {
                    self.audio_playback_author_binding =
                        self.current_audio_playback_author_binding()?;
                }
                if acknowledged && let Some(target) = state_entry {
                    self.finish_native_author_state_entry_product(generation, target, handled_at)?;
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeAuthorStateEntryRequired {
                pending_generation,
                final_output,
                final_media_anchor,
                ..
            } => self.observe_native_author_state_entry_retirement(
                pending_generation,
                final_output,
                final_media_anchor,
                false,
                handled_at,
            ),
            AudioPlaybackEvent::NativeAuthorStateEntryOutputQuiesced {
                pending_generation,
                final_output,
                final_media_anchor,
                ..
            } => self.observe_native_author_state_entry_retirement(
                pending_generation,
                final_output,
                final_media_anchor,
                true,
                handled_at,
            ),
            AudioPlaybackEvent::NativeAuthorPending { .. } => {
                self.set_status_hint(AppMessage::new("native-editor-control-pending"), false);
                Ok(())
            }
            AudioPlaybackEvent::NativeEditorCleanupRequired {
                pending_generation,
                final_output,
                final_media_anchor,
                target,
                ..
            } => {
                if self.audio_playback.native_control_hold_generation() != Some(pending_generation)
                    || self.audio_playback.native_editor_cleanup_target() != Some(target)
                {
                    return Ok(());
                }
                if self.is_playing() {
                    let now = self
                        .playback_timestamp_for_observation(handled_at)
                        .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
                        .map_err(|error| {
                            transport_action_error("native_editor_cleanup_hold", error)
                        })?;
                    let observation = self
                        .native_pending_clock_observation(final_output, final_media_anchor, false)
                        .ok()
                        .flatten();
                    if self
                        .playback_engine
                        .hold_for_native_audio_control(pending_generation, observation, now)
                        .is_err()
                    {
                        self.playback_engine
                            .hold_for_native_audio_control(pending_generation, None, now)
                            .map_err(|error| {
                                transport_action_error("native_editor_cleanup_hold", error)
                            })?;
                    }
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeEditorCleanupOutputQuiesced {
                pending_generation,
                final_output,
                final_media_anchor,
                target,
            } => {
                if self.audio_playback.native_control_hold_generation() != Some(pending_generation)
                    || self.audio_playback.native_editor_cleanup_target() != Some(target)
                {
                    return Ok(());
                }
                let now = self
                    .playback_timestamp_for_observation(handled_at)
                    .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
                    .map_err(|error| {
                        transport_action_error("native_editor_cleanup_final", error)
                    })?;
                let ticket = if self.is_playing() {
                    let ticket = self
                        .playback_engine
                        .hold_for_native_audio_control(pending_generation, None, now)
                        .map_err(|error| {
                            transport_action_error("native_editor_cleanup_final", error)
                        })?;
                    let observation = self
                        .native_pending_clock_observation(final_output, final_media_anchor, true)
                        .ok()
                        .flatten();
                    if !self
                        .playback_engine
                        .finalize_native_audio_control_hold(ticket, observation, now)
                        .map_err(|error| {
                            transport_action_error("native_editor_cleanup_final", error)
                        })?
                    {
                        self.playback_engine
                            .finalize_native_audio_control_hold(ticket, None, now)
                            .map_err(|error| {
                                transport_action_error("native_editor_cleanup_final", error)
                            })?;
                    }
                    Some(ticket)
                } else {
                    None
                };
                let anchor = self.authoritative_audio_anchor(
                    &self.playback_engine,
                    now,
                    "native_editor_cleanup_final",
                )?;
                self.audio_playback
                    .finalize_native_control_anchor(pending_generation, anchor)
                    .map_err(|error| {
                        transport_action_error("native_editor_cleanup_final", error)
                    })?;
                if self.audio_playback.snapshot(AudioPlaybackMode::Idle).state
                    == mondrian_media::AudioPlaybackState::EditorCleanupCompletePaused
                    && let Some(ticket) = ticket
                {
                    self.playback_engine
                        .finish_native_audio_control_hold_paused(ticket, now)
                        .map_err(|error| {
                            transport_action_error("native_editor_cleanup_paused", error)
                        })?;
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeEditorCleanupReadyPaused { pending_generation, target } => {
                if self.audio_playback.native_control_hold_generation() != Some(pending_generation)
                    || self.audio_playback.native_editor_cleanup_target() != Some(target)
                {
                    return Ok(());
                }
                if let Some(ticket) = self.playback_engine.native_audio_control_hold_ticket() {
                    if ticket.pending_generation() != pending_generation {
                        return Ok(());
                    }
                    let now = self
                        .playback_timestamp_for_observation(handled_at)
                        .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
                        .map_err(|error| {
                            transport_action_error("native_editor_cleanup_paused", error)
                        })?;
                    self.playback_engine
                        .finish_native_audio_control_hold_paused(ticket, now)
                        .map_err(|error| {
                            transport_action_error("native_editor_cleanup_paused", error)
                        })?;
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeEditorAttachmentObserved { observation, .. } => {
                self.observe_native_audio_editor_attachment(*observation);
                Ok(())
            }
            AudioPlaybackEvent::NativeParameterQueryCompleted {
                ticket,
                renderer_id,
                generation,
                query,
                completion,
            } => {
                self.observe_native_audio_parameter_query(
                    ticket,
                    renderer_id,
                    generation,
                    query,
                    completion,
                );
                Ok(())
            }
            AudioPlaybackEvent::NativeParameterObservationsObserved { observation, .. } => {
                self.observe_native_audio_parameter_observation(*observation);
                Ok(())
            }
            AudioPlaybackEvent::NativePortNamesObserved { source, locator, observation } => {
                self.observe_live_audio_port_names(
                    source,
                    locator,
                    observation.map(|value| *value),
                );
                Ok(())
            }
            AudioPlaybackEvent::NativeDiagnosticsObserved { renderer_id, generation, batch } => {
                // Media admitted this completion against its actual renderer/generation.
                // Readiness and log provenance grant no native author permission.
                tracing::debug!(
                    ?renderer_id,
                    generation,
                    "current native audio diagnostics observed"
                );
                self.publish_native_audio_diagnostics(*batch);
                Ok(())
            }
            AudioPlaybackEvent::NativeAuthorProposalObserved {
                renderer_id,
                generation,
                proposal,
            } => self.observe_native_audio_author_delivery(
                renderer_id,
                generation,
                *proposal,
                handled_at,
            ),
            AudioPlaybackEvent::NativeAuthorTerminalBatchPrepared {
                renderer_id,
                generation,
                proposal,
                key,
            } => self.observe_native_audio_terminal_prepared(
                renderer_id,
                generation,
                *proposal,
                key,
                handled_at,
            ),
            AudioPlaybackEvent::NativeAuthorTerminalBatchObserved {
                renderer_id,
                generation,
                proposal,
                key,
                status,
            } => {
                if self.observe_native_audio_terminal_status(
                    renderer_id,
                    generation,
                    *proposal,
                    key,
                    status,
                    handled_at,
                )? && self
                    .native_audio_author_work
                    .as_ref()
                    .zip(self.native_audio_renderer.as_ref())
                    .is_some_and(|(work, source)| {
                        work.snapshot_current_for_source(source, &self.audio_playback)
                    })
                {
                    self.audio_playback_author_binding =
                        self.current_audio_playback_author_binding()?;
                }
                Ok(())
            }
            AudioPlaybackEvent::NativeObservationPollRefused {
                renderer_id,
                generation,
                reason,
            } => {
                tracing::warn!(
                    ?renderer_id,
                    generation,
                    ?reason,
                    "native audio diagnostic observation refused; PCM validity unchanged"
                );
                Ok(())
            }
            AudioPlaybackEvent::NativeOwnerBindingsObserved { renderer_id, generation, status } => {
                // This is a current-generation readiness observation, never an
                // author lease or permission to write values. Editor actions
                // still require the sole Runtime's exact live binding record.
                tracing::debug!(
                    ?renderer_id,
                    generation,
                    ?status,
                    "native audio binding readiness observed"
                );
                Ok(())
            }
            AudioPlaybackEvent::UnderrunObserved {
                stream_generation,
                delta_frames,
                interval_total_frames,
            } => {
                if let Err(error) = self.playback_evidence.observe_audio_underrun(
                    self.playback_engine.monotonic_high_water(),
                    self.playback_engine.snapshot().epoch,
                    delta_frames,
                    false,
                ) {
                    tracing::warn!(%error, "rejected Playback Evidence underrun observation");
                }
                tracing::debug!(
                    stream_generation,
                    delta_frames,
                    interval_total_frames,
                    "audio output underrun observed"
                );
                Ok(())
            }
            AudioPlaybackEvent::UnderrunRecoveryStarted {
                stream_generation,
                missing_frames,
                threshold_frames,
                final_output,
                final_media_anchor,
            } => {
                if let Err(error) = self.playback_evidence.observe_audio_underrun(
                    self.playback_engine.monotonic_high_water(),
                    self.playback_engine.snapshot().epoch,
                    0,
                    true,
                ) {
                    tracing::warn!(%error, "rejected Playback Evidence underrun recovery");
                }
                self.observe_final_audio_clock_before_recovery(
                    final_output,
                    final_media_anchor,
                    handled_at,
                )?;
                tracing::warn!(
                    stream_generation,
                    missing_frames,
                    threshold_frames,
                    "sustained audio underrun; using Synthetic Clock Master during reprime"
                );
                Ok(())
            }
        }
    }

    fn handoff_audio_device_to_synthetic(
        &mut self,
        action: &str,
        observed_at: Instant,
    ) -> mondrian_core::Result<()> {
        let observed_timestamp = self
            .playback_timestamp_for_observation(observed_at)
            .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
            .map_err(|error| transport_action_error(action, error))?;
        let mut engine = self.playback_engine.clone();
        engine
            .audio_device_lost(observed_timestamp)
            .map_err(|error| transport_action_error(action, error))?;
        self.playback_engine = engine;
        self.reanchor_playback_observation_projection_at(
            observed_at,
            self.playback_engine.monotonic_high_water(),
        );
        self.capture_playback_evidence();
        Ok(())
    }

    fn observe_final_audio_clock_before_recovery(
        &mut self,
        output: RealtimeAudioOutputSnapshot,
        media_anchor: AudioSamplePosition,
        handled_at: Instant,
    ) -> mondrian_core::Result<()> {
        let loss_timestamp = self
            .playback_timestamp_for_observation(handled_at)
            .map(|timestamp| timestamp.max(self.playback_engine.monotonic_high_water()))
            .map_err(|error| transport_action_error("audio_recovery_handoff", error))?;
        let already_audio_master =
            self.playback_engine.snapshot().clock_master == Some(ClockMaster::AudioDevice);
        let final_observation = self
            .playback_timestamp_for_observation(output.captured_at)
            .and_then(|captured_at| {
                audio_device_clock_observation(
                    output,
                    self.playback_engine.snapshot().epoch,
                    captured_at,
                    already_audio_master,
                    media_anchor,
                    false,
                    true,
                )
            })
            .map(Some)
            .unwrap_or_else(|error| {
                tracing::warn!(
                    %error,
                    stream_generation = output.stream_generation,
                    "ignored invalid frozen audio-clock evidence before mandatory Synthetic handoff"
                );
                None
            });
        let mut engine = self.playback_engine.clone();
        let application = engine
            .audio_device_lost_with_final_observation(
                output.stream_generation,
                final_observation,
                loss_timestamp,
            )
            .map_err(|error| transport_action_error("audio_recovery_handoff", error))?;
        if final_observation.is_some() && !application.final_observation_applied() {
            tracing::warn!(
                stream_generation = output.stream_generation,
                reason = ?application.final_observation(),
                "frozen audio-clock observation was not applied before handoff"
            );
        }
        self.playback_engine = engine;
        self.reanchor_playback_observation_projection_at(
            handled_at,
            self.playback_engine.monotonic_high_water(),
        );
        self.capture_playback_evidence();
        Ok(())
    }

    fn observe_audio_output_clock(
        &mut self,
        audio: AudioPlaybackSnapshot,
        handled_at: Instant,
    ) -> mondrian_core::Result<()> {
        let Some(mut snapshot) = audio.output else {
            if self.playback_engine.snapshot().clock_master == Some(ClockMaster::AudioDevice) {
                self.handoff_audio_device_to_synthetic("audio_output_unavailable", handled_at)?;
            }
            return Ok(());
        };
        if !self.is_playing() {
            return Ok(());
        }
        let Some(media_anchor) = audio.media_anchor else {
            if self.playback_engine.snapshot().clock_master == Some(ClockMaster::AudioDevice) {
                self.handoff_audio_device_to_synthetic(
                    "audio_media_anchor_unavailable",
                    handled_at,
                )?;
            }
            return Ok(());
        };
        let projection_anchor = self.playback_observation_instant_anchor;
        let projected_at = snapshot.captured_at.max(projection_anchor);
        let projected_timestamp = self
            .playback_timestamp_for_observation(projected_at)
            .map_err(|error| transport_action_error("observe_audio_output_clock", error))?;
        let engine_high_water = self.playback_engine.monotonic_high_water();
        let observed_timestamp = projected_timestamp.max(engine_high_water);
        // The device may return its last coherent sample during contention.
        // Age that sample through both the App projection and the Engine's
        // high-water mark, without inventing additional consumed frames.
        let elapsed_in_projection = observed_timestamp.duration_since_origin()
            - projected_timestamp.duration_since_origin();
        let elapsed = projected_at
            .duration_since(snapshot.captured_at)
            .checked_add(elapsed_in_projection)
            .ok_or_else(|| {
                transport_action_error(
                    "observe_audio_output_clock",
                    mondrian_playback::PlaybackError::TransportArithmeticOverflow,
                )
            })?;
        snapshot = age_audio_output_snapshot(snapshot, elapsed)
            .map_err(|error| transport_action_error("observe_audio_output_clock", error))?;
        let already_audio_master =
            self.playback_engine.snapshot().clock_master == Some(ClockMaster::AudioDevice);
        let observation = audio_device_clock_observation(
            snapshot,
            self.playback_engine.snapshot().epoch,
            observed_timestamp,
            already_audio_master,
            media_anchor,
            audio.activation_preroll_satisfied,
            false,
        )
        .map_err(|error| transport_action_error("observe_audio_output_clock", error))?;
        let mut engine = self.playback_engine.clone();
        let engine_snapshot = engine
            .observe_audio_device_clock(observation)
            .map_err(|error| transport_action_error("observe_audio_output_clock", error))?;
        let phase_rejected = observation.state == AudioDeviceClockState::Running
            && !already_audio_master
            && engine_snapshot.clock_master != Some(ClockMaster::AudioDevice)
            && engine_snapshot.audio_handoff.is_some_and(|handoff| {
                handoff.stream_generation == observation.stream_generation
                    && handoff.status == mondrian_playback::AudioClockHandoffStatus::PhaseRejected
            });
        if phase_rejected {
            let restart_anchor = self.authoritative_audio_anchor(
                &engine,
                engine.monotonic_high_water(),
                "audio_phase_rejection",
            )?;
            self.audio_playback
                .validate_anchor(restart_anchor)
                .map_err(|error| transport_action_error("audio_phase_rejection", error))?;
            self.audio_playback
                .recover_at(restart_anchor)
                .map_err(|error| transport_action_error("audio_phase_rejection", error))?;
        }
        self.playback_engine = engine;
        if projected_at == snapshot.captured_at && projected_timestamp >= engine_high_water {
            self.reanchor_playback_observation_projection_at(
                snapshot.captured_at,
                self.playback_engine.monotonic_high_water(),
            );
        }
        self.capture_playback_evidence();
        Ok(())
    }

    fn require_transport_sequence(&self, action: &str) -> mondrian_core::Result<()> {
        self.viewer_sequence()
            .filter(|_| self.source_transport_available())
            .map(|_| ())
            .ok_or_else(|| transport_action_error(action, "there is no active Sequence to bind"))
    }

    pub(super) fn audio_playback_renderer(
        &self,
        action: &str,
    ) -> mondrian_core::Result<Option<PreparedTimelineAudioSource>> {
        let sequence = self
            .viewer_sequence()
            .filter(|_| self.source_transport_available())
            .ok_or_else(|| {
                transport_action_error(action, "there is no active Sequence to compile")
            })?;
        // Existence is checked before the unavailable fallback. A failed
        // retained restart is still an owner, never permission for cold rebuild.
        if self.audio_playback.has_retained_native_reprepare() {
            return self.retained_native_reprepare_source(action, sequence.id).map(Some);
        }
        if !self.audio_playback.execution_available() {
            return Ok(None);
        }
        if let Some(retained) = self.retained_native_author_state_entry_source(sequence.id) {
            return Ok(Some(retained));
        }
        match self.capture_timeline_audio_preparation(action, sequence)? {
            Some(request) => request.prepare(action),
            None => Ok(None),
        }
    }

    fn capture_timeline_audio_preparation(
        &self,
        action: &str,
        sequence: &Sequence,
    ) -> mondrian_core::Result<Option<TimelineAudioPreparation>> {
        let Some(library) = self.asset_library_handle() else {
            // Direct headless/UI model fixtures may carry a Sequence without a
            // Project Session. Such a fixture is silent only when it has no
            // authored audio placement; real Projects always own a library.
            if sequence.audio_tracks.iter().all(|track| track.clips.is_empty()) {
                return Ok(None);
            }
            return Err(transport_action_error(
                action,
                "the active Sequence has audio placements but no Asset Library authority",
            ));
        };
        let author = self.authoring.as_ref().ok_or_else(|| {
            transport_action_error(action, "there is no Authoring Session to bind")
        })?;
        let authoring_session_id = author.session_id();
        let runtime_grant = self.execution_resources.decision().audio.runtime_grant;
        let audition = self.audio_monitoring.audition_overlay(authoring_session_id, sequence);
        let AppAudioPlayback::Available(playback) = &self.audio_playback else {
            return Err(transport_action_error(
                action,
                "Audio Playback execution is unavailable",
            ));
        };
        Ok(Some(TimelineAudioPreparation {
            authoring_session_id,
            author: author.execution_snapshot(),
            sequence: sequence.clone(),
            sequences: self.viewer_sequences().to_vec(),
            library,
            source_cache: Arc::clone(&self.audio_source_cache),
            runtime_grant,
            audition,
            sample_rate: self.audio_sample_rate,
            output_layout: playback.output_layout(),
            max_block_frames: playback.render_chunk_frames(),
            processor_resolver: Arc::clone(&self.audio_processor_resolver),
            native_child_settlement: self.audio_playback.native_child_settlement_registrar(),
        }))
    }

    pub(super) fn commit_audio_playback(
        &mut self,
        action: &str,
        anchor: AudioSamplePosition,
        source: Option<PreparedTimelineAudioSource>,
    ) -> mondrian_core::Result<()> {
        self.commit_audio_playback_with_loop(
            action,
            anchor,
            source,
            self.playback_engine.sample_loop(),
        )
    }

    fn commit_audio_playback_with_loop(
        &mut self,
        action: &str,
        anchor: AudioSamplePosition,
        source: Option<PreparedTimelineAudioSource>,
        sample_loop: Option<AudioSampleLoop>,
    ) -> mondrian_core::Result<()> {
        let binding = self.current_audio_playback_author_binding()?;
        self.install_audio_playback(action, anchor, source, binding, sample_loop)
    }

    fn install_audio_playback(
        &mut self,
        action: &str,
        anchor: AudioSamplePosition,
        source: Option<PreparedTimelineAudioSource>,
        binding: Option<AudioPlaybackAuthorBinding>,
        sample_loop: Option<AudioSampleLoop>,
    ) -> mondrian_core::Result<()> {
        if let Some(source) = source {
            let concrete = Arc::downgrade(&source.renderer);
            let identity: std::sync::Weak<dyn AudioPcmRenderer> = concrete.clone();
            let retained_entry = self
                .audio_playback
                .native_author_state_entry_target()
                .filter(|_| self.audio_playback.matches_source_weak(&identity));
            let erased: Arc<dyn AudioPcmRenderer> = source.renderer;
            self.audio_playback
                .prepare(anchor, erased, source.continuity_model, sample_loop)
                .map_err(|error| transport_action_error(action, error))?;
            // An exact retained state-entry reprime keeps the same Source,
            // claim and parameter facts. Other successful preparations may
            // install a fresh claim even when the renderer Arc is unchanged.
            if retained_entry.is_none()
                || retained_entry != self.audio_playback.native_author_state_entry_target()
                || !self.audio_playback.matches_source_weak(&identity)
            {
                self.invalidate_native_audio_parameter_presentation();
            }
            self.native_audio_renderer = Some(concrete);
            self.audio_monitoring.bind_meter(
                source.authoring_session_id,
                source.sequence_id,
                source.meter_observer,
                source.delivery_evidence,
            );
        } else if self
            .viewer_sequence()
            .and_then(|sequence| self.retained_native_author_state_entry_source(sequence.id))
            .is_some()
        {
            // Pause/seek/stop change the sole Engine's intent and coordinate.
            // They do not replace a partially prepared same-child Runtime.
            self.audio_playback
                .reprime(anchor)
                .map_err(|error| transport_action_error(action, error))?;
        } else {
            self.audio_playback
                .clear_source(anchor)
                .map_err(|error| transport_action_error(action, error))?;
            self.audio_monitoring.clear_meter();
            self.native_audio_renderer = None;
            self.invalidate_native_audio_parameter_presentation();
        }
        self.audio_playback_author_binding = binding;
        Ok(())
    }

    fn retained_native_reprepare_source(
        &self,
        action: &str,
        sequence: mondrian_core::SequenceId,
    ) -> mondrian_core::Result<PreparedTimelineAudioSource> {
        let refused = || {
            transport_action_error(action,
            "retained native restart Source cannot be replaced or resumed under changed execution")
        };
        let output_layout = self.audio_playback.output_layout().ok_or_else(refused)?;
        let weak = self.native_audio_renderer.as_ref().ok_or_else(refused)?;
        let identity: std::sync::Weak<dyn AudioPcmRenderer> = weak.clone();
        if !self.audio_playback.matches_source_weak(&identity) {
            return Err(refused());
        }
        // The actual Media slot proves a strong owner before this temporary
        // upgrade. No stale Weak can become the last native owner on the UI.
        let session = self.authoring_session_id().ok_or_else(refused)?;
        let current = self
            .viewer_sequence()
            .filter(|value| value.id == sequence)
            .ok_or_else(refused)?;
        if self.current_audio_playback_author_binding()? != self.audio_playback_author_binding {
            return Err(refused());
        }
        let renderer = weak.upgrade().ok_or_else(refused)?;
        let audition = self.audio_monitoring.audition_overlay(session, current);
        if !renderer.same_presentation_execution(&audition, self.audio_sample_rate, output_layout) {
            return Err(refused());
        }
        Ok(PreparedTimelineAudioSource {
            continuity_model: renderer.continuity_model(),
            meter_observer: renderer.meter_observer(),
            delivery_evidence: renderer.delivery_evidence(),
            renderer,
            authoring_session_id: session,
            sequence_id: sequence,
        })
    }

    fn retained_native_author_state_entry_source(
        &self,
        sequence: mondrian_core::SequenceId,
    ) -> Option<PreparedTimelineAudioSource> {
        let target = self.audio_playback.native_author_state_entry_target();
        let session = self.authoring_session_id()?;
        let renderer = self.native_audio_author_work.as_ref()?.retained_state_entry_source(
            target,
            session,
            sequence,
            &self.audio_playback,
        )?;
        let current = self.viewer_sequence().filter(|current| current.id == sequence)?;
        let audition = self.audio_monitoring.audition_overlay(session, current);
        if !renderer.same_presentation_execution(
            &audition,
            self.audio_sample_rate,
            self.audio_playback.output_layout()?,
        ) {
            return None;
        }
        Some(PreparedTimelineAudioSource {
            continuity_model: renderer.continuity_model(),
            meter_observer: renderer.meter_observer(),
            delivery_evidence: renderer.delivery_evidence(),
            renderer,
            authoring_session_id: session,
            sequence_id: sequence,
        })
    }

    fn compile_audio_author_closure(
        &self,
        session_id: AuthoringSessionId,
        root: &Sequence,
        sequences: &[Sequence],
    ) -> mondrian_core::Result<mondrian_audio::AudioDependencyClosure> {
        compile_audio_author_closure(
            root,
            sequences,
            self.audio_monitoring.audition_overlay(session_id, root),
        )
    }

    /// A busy Source can retain custody while an author-only edit publishes.
    /// Compare the two author collections, not an absent or stale installed
    /// binding. Sequence edits do not change the sample rate or Asset Library.
    pub(super) fn validate_audio_authoring_candidate(
        &self,
        candidates: &[Sequence],
        refusal: mondrian_core::MondrianError,
    ) -> mondrian_core::Result<()> {
        // Program author changes do not replace the independently derived,
        // currently installed Source graph.
        if self.source_monitor().is_some() {
            return Ok(());
        }
        let Some((session_id, before)) = self.authoring_session_id().zip(self.active_sequence())
        else {
            return Ok(());
        };
        let comparison = (|| -> mondrian_core::Result<bool> {
            let after =
                candidates.iter().find(|sequence| sequence.id == before.id).ok_or_else(|| {
                    transport_action_error(
                        "audio_author_binding",
                        "prepared collection lost the active Sequence",
                    )
                })?;
            let before = self.compile_audio_author_closure(session_id, before, self.sequences())?;
            let after = self.compile_audio_author_closure(session_id, after, candidates)?;
            Ok(before == after)
        })();
        match comparison {
            Ok(true) => Ok(()),
            Ok(false) => Err(refusal),
            Err(error) => {
                tracing::warn!(%error, "cannot establish unchanged audio for a busy author edit");
                Err(refusal)
            }
        }
    }

    pub(super) fn current_audio_playback_author_binding(
        &self,
    ) -> mondrian_core::Result<Option<AudioPlaybackAuthorBinding>> {
        if !self.source_transport_available() {
            return Ok(None);
        }
        let Some((session_id, sequence)) = self.authoring_session_id().zip(self.viewer_sequence())
        else {
            return Ok(None);
        };
        let closure =
            self.compile_audio_author_closure(session_id, sequence, self.viewer_sequences())?;
        let asset_library_revision = if closure.media_components().is_empty() {
            None
        } else {
            self.asset_library_handle()
                .map(|library| library.database_revision())
                .transpose()
                .map_err(|error| transport_action_error("audio_author_binding", error))?
        };
        Ok(Some(AudioPlaybackAuthorBinding {
            session_id,
            root_sequence_id: sequence.id,
            closure,
            asset_library_revision,
            sample_rate: self.audio_sample_rate,
        }))
    }

    /// An authored child must be reachable in the installed audio graph.
    /// The caller separately checks the actual renderer and PCM generation.
    pub(super) fn native_author_playback_root(
        &self,
        authored: mondrian_core::SequenceId,
    ) -> Option<mondrian_core::SequenceId> {
        let root = self.active_sequence()?.id;
        let binding = self.audio_playback_author_binding.as_ref()?;
        (binding.root_sequence_id == root
            && self.authoring_session_id() == Some(binding.session_id)
            && binding.closure.sequence_ids().contains(&authored))
        .then_some(root)
    }

    /// Every author transaction reaches this seam. Changes to the compiled
    /// audible closure reconcile the prepared Source, including while paused;
    /// opacity, visibility and author-only metadata preserve processor history.
    pub(super) fn reconcile_audio_after_authoring_commit(&mut self) {
        if self
            .current_audio_playback_author_binding()
            .is_ok_and(|binding| binding == self.audio_playback_author_binding)
        {
            if self.audio_source_preparation.binding.as_ref().is_some_and(|binding| {
                matches!(binding.target, AudioPreparationTarget::Authoring { .. })
            }) {
                self.audio_source_preparation.cancel();
            }
            if let Some(renderer) =
                self.native_audio_renderer.as_ref().and_then(std::sync::Weak::upgrade)
                && let Some(author) = self.authoring.as_ref()
                && let Err(error) =
                    renderer.rebind_unchanged_author_snapshot(author.execution_snapshot())
            {
                tracing::warn!(%error, "unchanged audio source author metadata was superseded");
            }
            return;
        }
        // The author transaction is already committed. Live native work still
        // owns this Source; refusal cannot flow into the refresh helper's
        // failure cleanup, which would otherwise retire that same owner.
        if let Err(error) = self.validate_audio_source_replacement_admission(
            "authoring_commit",
            "audio Source replacement",
        ) {
            tracing::warn!(%error, "audio Source replacement refused after authoring committed");
            self.set_status_hint(
                AppMessage::new("status-audio-prepare-failed")
                    .with_text("error", format!("Authoring committed; {error}")),
                true,
            );
            return;
        }
        self.reconcile_audio_after_committed_authoring_change("authoring_commit");
    }

    fn prepare_audio_playback(&mut self, anchor: AudioSamplePosition) -> mondrian_core::Result<()> {
        let renderer = self.audio_playback_renderer("prepare_audio_playback")?;
        self.commit_audio_playback("prepare_audio_playback", anchor, renderer)
    }

    /// Invalidate prepared audio after Timeline audio authoring or Asset source
    /// binding changes without changing transport authority.
    pub(super) fn refresh_audio_playback_after_program_change(
        &mut self,
    ) -> mondrian_core::Result<()> {
        if !self.source_transport_available() {
            return Ok(());
        }
        if self.audio_source_preparation.is_pending_seek() && self.is_playing() {
            return self.seek_viewer(self.viewer_frame(), self.last_timeline_seek_source);
        }
        let transport = self.playback_engine.snapshot();
        let audio = self.audio_playback_snapshot();
        if transport.state == TransportState::Playing
            && transport.rate.supports_realtime_audio()
            && audio.output.is_some_and(|output| output.active)
            && self
                .validate_audio_source_replacement_admission(
                    "audio_author_reconcile",
                    "audio Source replacement",
                )
                .is_ok()
            && let Some(sequence) = self.viewer_sequence()
            && let Some(request) =
                self.capture_timeline_audio_preparation("audio_author_reconcile", sequence)?
        {
            let binding = AudioPreparationBinding::new(
                &request,
                AudioPreparationTarget::Authoring {
                    epoch: transport.epoch,
                    media_generation: audio.generation,
                },
            )?;
            self.audio_source_preparation.start()?;
            self.audio_source_preparation.submit(binding, request);
            return Ok(());
        }
        self.audio_source_preparation.cancel();
        let anchor = self.authoritative_audio_anchor(
            &self.playback_engine,
            self.playback_engine.monotonic_high_water(),
            "refresh_audio_playback",
        )?;
        if self.is_playing() && self.playback_engine.snapshot().rate.supports_realtime_audio() {
            self.prepare_audio_playback(anchor)
        } else {
            self.commit_audio_playback("refresh_audio_playback", anchor, None)
        }
    }

    /// Reconcile runtime audio after an author transaction that is already
    /// committed and therefore cannot be rolled back by an Adapter failure.
    /// Failure clears the old source so stale PCM cannot masquerade as the new
    /// Sequence, then records both the primary and cleanup outcome explicitly.
    pub(super) fn reconcile_audio_after_committed_authoring_change(&mut self, context: &str) {
        if let Err(error) = self.refresh_audio_playback_after_program_change() {
            self.clear_audio_after_failed_author_refresh(context, &error);
        }
    }

    fn clear_audio_after_failed_author_refresh(
        &mut self,
        context: &str,
        error: &mondrian_core::MondrianError,
    ) {
        self.audio_playback_author_binding = None;
        tracing::error!(%error, context, "failed to prepare audio after committed authoring change");
        let cleanup = self
            .authoritative_audio_anchor(
                &self.playback_engine,
                self.playback_engine.monotonic_high_water(),
                "clear_stale_audio",
            )
            .and_then(|anchor| {
                self.audio_playback
                    .clear_source(anchor)
                    .map_err(|cleanup_error| {
                        transport_action_error("clear_stale_audio", cleanup_error)
                    })
                    .map(|()| {
                        self.audio_monitoring.clear_meter();
                        self.native_audio_renderer = None;
                        self.invalidate_native_audio_parameter_presentation();
                    })
            });
        if let Err(cleanup_error) = cleanup {
            tracing::error!(
                %cleanup_error,
                context,
                "failed to clear stale audio after committed authoring change"
            );
        }
        self.set_status_hint(
            AppMessage::new("status-audio-prepare-failed").with_text("error", error.to_string()),
            true,
        );
    }

    /// Apply a post-commit playhead convenience move without misreporting the
    /// already-completed Author Transaction as failed. Transport rejection is
    /// retained as explicit diagnostics and leaves the committed author state
    /// untouched.
    pub(super) fn reconcile_playhead_after_committed_authoring_change(
        &mut self,
        frame: i64,
        context: &str,
    ) {
        let result = match self.reconcile_parked_program_transport(Some(frame), Instant::now()) {
            Ok(true) => Ok(()),
            Ok(false) => self.seek_viewer(frame, TimelineSeekSource::Settled),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::error!(%error, context, "failed to move playhead after committed authoring change");
        }
    }

    fn request_audio_idle_warmup(&mut self) {
        if !self.source_transport_available() {
            self.audio_idle_warmup.set_automatic_policy_enabled(false);
            self.audio_idle_warmup.set_dispatch_enabled(false);
            self.audio_idle_warmup.bind_authoring(None);
            return;
        }
        let resource_decision = self.execution_resources.decision();
        let audio_decision = resource_decision.audio;
        let warmup_windows = audio_decision.idle_warmup_windows;
        let automatic_policy_enabled = audio_idle_warmup_enabled() && warmup_windows > 0;
        let dispatch_enabled = audio_decision.idle_warmup_dispatch_enabled;
        self.audio_idle_warmup.set_automatic_policy_enabled(automatic_policy_enabled);
        self.audio_idle_warmup.set_dispatch_enabled(dispatch_enabled);
        self.synchronize_audio_idle_warmup_binding();
        if !automatic_policy_enabled {
            return;
        }
        let Some(output_layout) = self.audio_playback.output_layout() else {
            return;
        };

        let Some(seq) = self.viewer_sequence() else {
            return;
        };
        let Some(library) = self.asset_library_handle() else {
            self.audio_idle_warmup.bind_authoring(None);
            return;
        };
        let Ok(asset_library_revision) = library.database_revision() else {
            self.audio_idle_warmup.bind_authoring(None);
            return;
        };
        let Some(project_id) = self.project_id() else {
            return;
        };
        let Some(authoring_session_id) = self.authoring_session_id() else {
            return;
        };
        let binding = AudioIdleWarmupAuthorBinding {
            project_id,
            authoring_session_id,
            author_generation: self.project_author_generation(),
            asset_library_revision,
        };
        self.audio_idle_warmup.bind_authoring(Some(binding));

        let Ok(rate) = AudioSampleRate::new(self.audio_sample_rate) else {
            return;
        };
        let Ok(center_time) = TimelineTime::from_frame_position(FramePosition::new(
            self.viewer_frame().max(0),
            seq.time_base(),
        )) else {
            return;
        };
        let Ok(center) = AudioSamplePosition::from_timeline_time(
            center_time,
            rate,
            AudioSampleRounding::Nearest,
        ) else {
            return;
        };
        let chunk_frames = u64::from(self.audio_sample_rate)
            .saturating_mul(u64::from(AUDIO_IDLE_WARMUP_CHUNK_MILLIS))
            .saturating_add(500)
            / 1_000;
        let chunk_frames = (chunk_frames as usize).max(1);
        let key = AudioIdleWarmupDemand::key(
            binding,
            seq,
            center.sample(),
            warmup_windows,
            chunk_frames,
            self.audio_sample_rate,
            output_layout,
            audio_decision.runtime_grant,
        );
        if !self.audio_idle_warmup.wants_demand(key) {
            return;
        }
        let demand = AudioIdleWarmupDemand::from_key(
            key,
            seq.clone(),
            self.viewer_sequences().to_vec(),
            library,
            Arc::clone(&self.audio_source_cache),
        );
        if self.audio_idle_warmup.submit(demand) == AudioIdleWarmupSubmitOutcome::Queued {
            // Publishing queued demand lets the fair cross-domain allocator
            // grant this worker without compiling/rendering on the UI thread.
            let _ = self.refresh_internal_execution_resource_decision();
        }
    }

    pub(super) fn synchronize_audio_idle_warmup_binding(&self) {
        let binding = self
            .project_id()
            .zip(self.authoring_session_id())
            .zip(self.asset_library_handle())
            .and_then(|((project_id, authoring_session_id), library)| {
                let asset_library_revision = library.database_revision().ok()?;
                Some(AudioIdleWarmupAuthorBinding {
                    project_id,
                    authoring_session_id,
                    author_generation: self.project_author_generation(),
                    asset_library_revision,
                })
            });
        self.audio_idle_warmup.bind_authoring(binding);
    }

    /// Poll bounded terminal evidence from the idle-audio preparation worker.
    pub fn poll_audio_idle_warmup(&mut self) -> bool {
        let delta = self
            .audio_idle_warmup
            .terminal_delta_after(self.audio_idle_warmup_terminal_cursor);
        if delta.records.is_empty() && !delta.retention_gap {
            return false;
        }
        if delta.retention_gap {
            tracing::warn!(
                observed_terminal_sequence = self.audio_idle_warmup_terminal_cursor,
                next_terminal_sequence = delta.next_cursor,
                "Audio idle-warmup terminal consumer crossed bounded retention"
            );
        }
        for terminal in &delta.records {
            if terminal.evidence.disposition == mondrian_core::ExecutionTerminalDisposition::Failed
            {
                tracing::debug!(
                    request_id = terminal.identity.request_id,
                    author_generation = terminal.identity.author_generation,
                    sequence_id = %terminal.identity.sequence_id,
                    detail = terminal.failure_detail.as_deref().unwrap_or("unknown failure"),
                    "speculative Audio idle warmup failed"
                );
            }
        }
        self.audio_idle_warmup_terminal_cursor = delta.next_cursor;
        true
    }

    /// Return bounded diagnostics for speculative paused-audio preparation.
    pub fn audio_idle_warmup_diagnostics(&self) -> AudioIdleWarmupDiagnostics {
        self.audio_idle_warmup.diagnostics()
    }

    pub fn audio_developer_metrics_summary(&self) -> String {
        let snapshot = self.audio_playback.snapshot(self.audio_playback_mode());
        let buffered_frames = snapshot.output.map_or(0, |output| output.buffered_frames);
        let buffered_ms = buffered_frames as f64 / self.audio_sample_rate as f64 * 1000.0;
        let source_cache = self.audio_source_cache.diagnostics();
        let idle_warmup = self.audio_idle_warmup.diagnostics();
        format!(
            "Aud out:{:.0}ms inflight:{} srcCache:{}/{}MiB win:{}/{} sess:{}/{} trim:{}+{} fail:{} idle:{}/{} done:{} cancel:{} fail:{}",
            buffered_ms,
            snapshot.in_flight,
            source_cache.reserved_bytes / (1024 * 1024),
            source_cache.byte_budget / (1024 * 1024),
            source_cache.entries,
            source_cache.entry_capacity,
            source_cache.decoder_sessions,
            source_cache.decoder_session_capacity,
            source_cache.budget_trimmed_entries,
            source_cache.decoder_capacity_trim_evictions,
            source_cache.decode_failures,
            idle_warmup.queued,
            usize::from(idle_warmup.running.is_some()),
            idle_warmup.completions,
            idle_warmup.cancellations,
            idle_warmup.failures,
        )
    }

    /// Return bounded decoded-audio source residency and execution evidence.
    pub fn audio_source_cache_diagnostics(&self) -> AudioSourceCacheDiagnostics {
        self.audio_source_cache.diagnostics()
    }

    /// Return the current production Audio Playback lifecycle and CPAL callback evidence.
    pub fn audio_playback_snapshot(&self) -> AudioPlaybackSnapshot {
        self.audio_playback.snapshot(self.audio_playback_mode())
    }

    /// Current realtime-audio condition when the transport requests PCM.
    ///
    /// Idle and unsupported shuttle rates intentionally do not render audio.
    /// Projected health is read from the existing Audio Playback owner.
    pub(crate) fn requested_audio_playback_state(
        &self,
    ) -> Option<mondrian_media::AudioPlaybackState> {
        let mode = self.audio_playback_mode();
        if !matches!(
            mode,
            AudioPlaybackMode::Preroll | AudioPlaybackMode::Consume
        ) {
            return None;
        }
        let state = self.audio_playback.snapshot(mode).state;
        // A silent timeline intentionally installs no renderer and opens no
        // device. Preserve actual output loss and worker failures, including
        // processors that generate audio without an authored audio clip.
        if state == mondrian_media::AudioPlaybackState::DeviceUnavailable
            && self.native_audio_renderer.is_none()
        {
            return None;
        }
        Some(state)
    }

    /// Return current Audio ownership with cumulative failures from any
    /// terminally replaced execution owner carried forward.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn audio_endurance_snapshot(&self) -> AudioPlaybackSnapshot {
        self.audio_endurance_failure_ledger.project(self.audio_playback_snapshot())
    }

    #[cfg(any(test, feature = "validation"))]
    fn absorb_audio_endurance_failures(&mut self) {
        let retired = self.audio_playback_snapshot();
        self.audio_endurance_failure_ledger.absorb(retired);
    }

    /// Consume and synchronously close the Audio owner used by this App State.
    #[cfg(test)]
    pub(crate) fn shutdown_audio_playback_and_wait(
        &mut self,
    ) -> mondrian_media::AudioPlaybackShutdownEvidence {
        self.finish_audio_source_preparation(Instant::now() + Duration::from_secs(5));
        self.audio_playback.shutdown_and_wait(self.audio_sample_rate)
    }

    pub(crate) fn begin_audio_playback_endurance_shutdown(&mut self) {
        self.audio_source_preparation.shutdown();
        self.audio_playback.begin_endurance_shutdown();
    }

    fn finish_audio_source_preparation(&mut self, deadline: Instant) {
        if !self.audio_source_preparation.finish_until(deadline) {
            if let Some(registrar) = self.audio_playback.native_child_settlement_registrar() {
                registrar.mark_unavailable();
            }
            tracing::error!("audio source preparation did not join before shutdown");
        }
    }

    pub(crate) fn shutdown_audio_playback_until(
        &mut self,
        deadline: Instant,
    ) -> mondrian_media::AudioPlaybackShutdownEvidence {
        self.finish_audio_source_preparation(deadline);
        self.audio_playback.shutdown_until(self.audio_sample_rate, deadline)
    }

    /// Latest successful CPAL host/device/configuration negotiation evidence.
    ///
    /// This remains available after device loss so diagnostics can explain
    /// the exact physical contract preceding Synthetic Clock handoff.
    pub fn latest_audio_output_device_evidence(
        &self,
    ) -> Option<mondrian_media::RealtimeAudioOutputDeviceEvidence> {
        self.audio_playback.latest_output_device_evidence()
    }

    /// Request a real destroy-and-reopen cycle for the exact current CPAL
    /// generation. This exists only in validation builds and uses the normal
    /// device worker, callback quiescence, stream destruction, and reopen path.
    #[cfg(all(feature = "validation", test))]
    pub(crate) fn request_controlled_audio_output_recycle(
        &self,
        expected_stream_generation: u64,
    ) -> Result<(), mondrian_media::AudioPlaybackValidationError> {
        self.audio_playback
            .request_controlled_output_recycle(expected_stream_generation)
    }

    /// Explain why realtime PCM execution is unavailable, when App startup
    /// degraded transport to Synthetic Clock Master.
    pub fn audio_playback_unavailable_reason(&self) -> Option<&str> {
        self.audio_playback.unavailable_reason()
    }

    /// Advance playback by a deterministic interval from the current
    /// observation projection.
    ///
    /// Production Adapters should pass their one absolute process-monotonic
    /// observation to [`Self::advance_playback_clock_at`]. This relative seam
    /// is retained for deterministic tests and fixed-step validation only.
    pub fn advance_playback_clock(&mut self, elapsed: Duration) -> PlaybackAdvance {
        let Some(observed_at) = self.playback_observation_instant_anchor.checked_add(elapsed)
        else {
            let current_frame = self.viewer_frame().max(0);
            tracing::error!("rejected overflowing deterministic Playback clock advance");
            return PlaybackAdvance {
                previous_frame: current_frame,
                current_frame,
                frames_advanced: 0,
                status: PlaybackAdvanceStatus::WaitingForFrame,
            };
        };
        self.advance_playback_clock_at(observed_at)
    }

    /// Advance playback at one absolute process-monotonic observation.
    ///
    /// The App projects this instant once from its current Engine-time anchor.
    /// Viewer, audio, or preroll observations may move the Engine high-water
    /// and reanchor that projection between ticks; no caller-owned elapsed
    /// accumulator is therefore allowed to overlap-count the same interval.
    pub(crate) fn advance_playback_clock_at(&mut self, observed_at: Instant) -> PlaybackAdvance {
        let previous_frame = self.viewer_frame().max(0);
        if !self.is_playing() {
            return PlaybackAdvance {
                previous_frame,
                current_frame: previous_frame,
                frames_advanced: 0,
                status: PlaybackAdvanceStatus::Idle,
            };
        }
        let observed_timestamp = match self.playback_timestamp_for_observation(observed_at) {
            Ok(timestamp) => timestamp.max(self.playback_engine.monotonic_high_water()),
            Err(error) => {
                tracing::error!(%error, "rejected invalid Playback clock observation");
                return PlaybackAdvance {
                    previous_frame,
                    current_frame: previous_frame,
                    frames_advanced: 0,
                    status: PlaybackAdvanceStatus::WaitingForFrame,
                };
            }
        };
        let before = self.playback_engine.snapshot();
        let mut engine = self.playback_engine.clone();
        let snapshot = match engine.tick(observed_timestamp) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::error!(%error, "failed to advance Playback Session");
                return PlaybackAdvance {
                    previous_frame,
                    current_frame: previous_frame,
                    frames_advanced: 0,
                    status: PlaybackAdvanceStatus::WaitingForFrame,
                };
            }
        };
        self.playback_engine = engine;
        self.reanchor_playback_observation_projection(observed_at);
        self.capture_playback_evidence();
        self.trace_playback_preview_scale_change("clock_tick", before, snapshot);
        let target_frame = snapshot.position.frame;
        if snapshot.state == TransportState::Ended {
            self.settle_preview_access_source();
            // End-of-program suspension is runtime cleanup after the Engine has
            // already committed `Ended`; it cannot retroactively reject the
            // clock tick, so record cleanup failure explicitly.
            let cleanup = self
                .authoritative_audio_anchor(
                    &self.playback_engine,
                    self.playback_engine.monotonic_high_water(),
                    "playback_end",
                )
                .and_then(|anchor| {
                    self.audio_playback
                        .suspend(anchor)
                        .map_err(|error| transport_action_error("playback_end", error))
                });
            if let Err(error) = cleanup {
                tracing::error!(%error, "failed to suspend audio at end of Playback Session");
            }
            self.refresh_internal_execution_resource_decision();
            return PlaybackAdvance {
                previous_frame,
                current_frame: target_frame,
                frames_advanced: target_frame - previous_frame,
                status: PlaybackAdvanceStatus::ReachedEnd,
            };
        }
        if target_frame == previous_frame {
            return PlaybackAdvance {
                previous_frame,
                current_frame: previous_frame,
                frames_advanced: 0,
                status: PlaybackAdvanceStatus::WaitingForFrame,
            };
        }

        PlaybackAdvance {
            previous_frame,
            current_frame: target_frame,
            frames_advanced: target_frame - previous_frame,
            status: PlaybackAdvanceStatus::Advanced,
        }
    }

    /// Project the next Engine wake into the existing absolute observation clock.
    ///
    /// Adapter processing can age the last observation. Adding its relative
    /// delay to a later `Instant::now()` would renew the wake past its original
    /// phase or presentation boundary. An already-due wake remains in the past.
    pub fn playback_next_wake_deadline(&self) -> Option<Instant> {
        let playback = self.playback_next_wake().and_then(|wake| {
            let offset = self
                .playback_engine
                .monotonic_high_water()
                .duration_since_origin()
                .checked_sub(self.playback_observation_time_anchor.duration_since_origin())?
                .checked_add(clamp_playback_wake_delay(wake.after()))?;
            self.playback_observation_instant_anchor.checked_add(offset)
        });
        if self.audio_source_preparation.is_pending() {
            let poll = Instant::now() + Duration::from_millis(10);
            return Some(playback.map_or(poll, |deadline| deadline.min(poll)));
        }
        playback
    }

    /// Return the next Engine wake together with its authoritative reason.
    pub fn playback_next_wake(&self) -> Option<mondrian_playback::PlaybackWake> {
        if !self.is_playing() {
            return None;
        }
        self.playback_engine
            .next_wake(self.playback_engine.monotonic_high_water())
            .ok()
            .flatten()
    }

    pub fn current_frame(&self) -> i64 {
        self.program_transport_engine().snapshot().position.frame
    }

    pub fn current_timeline_time(&self) -> mondrian_core::Result<Option<TimelineTime>> {
        if self.active_sequence().is_none() {
            return Ok(None);
        }
        Ok(Some(TimelineTime::from_frame_position(
            self.program_transport_engine().snapshot().position,
        )?))
    }

    pub fn is_playing(&self) -> bool {
        matches!(
            self.playback_engine.snapshot().state,
            TransportState::Priming
                | TransportState::Playing
                | TransportState::Recovering
                | TransportState::HoldingForNativeAudioControl
        )
    }

    /// Whether transport is holding its clock anchor for bounded startup preroll.
    pub fn is_playback_priming(&self) -> bool {
        self.playback_engine.snapshot().state == TransportState::Priming
    }

    /// Feed current-session video lookahead into the authoritative Playback Engine.
    pub fn observe_video_preroll(
        &mut self,
        ready_media_frames: usize,
        preservable_media_frames: usize,
    ) -> bool {
        let Some(demand) = self.playback_engine.frame_demand().map(|demand| demand.identity())
        else {
            return false;
        };
        self.observe_video_preroll_at_wall(
            demand,
            ready_media_frames,
            preservable_media_frames,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            Instant::now(),
        )
    }

    pub(crate) fn observe_video_preroll_at_wall(
        &mut self,
        demand: FrameDemandIdentity,
        ready_media_frames: usize,
        preservable_media_frames: usize,
        bounded_cold_activation_ready: bool,
        presentation_successor: mondrian_playback::VideoPrerollSuccessor,
        observed_at: Instant,
    ) -> bool {
        let observation = VideoPrerollObservation {
            demand,
            ready_media_frames,
            preservable_media_frames,
            bounded_cold_activation_ready,
            presentation_successor,
        };
        let observed_timestamp = match self.playback_timestamp_for_observation(observed_at) {
            Ok(timestamp) => timestamp.max(self.playback_engine.monotonic_high_water()),
            Err(error) => {
                tracing::warn!(%error, ?observation, "rejected video preroll with an invalid observation timestamp");
                return false;
            }
        };
        let changed =
            match self.playback_engine.observe_video_preroll(observation, observed_timestamp) {
                Ok(changed) => changed,
                Err(error) => {
                    tracing::warn!(%error, ?observation, "rejected video preroll observation");
                    false
                }
            };
        let engine_now = self.playback_engine.monotonic_high_water();
        if changed {
            self.reanchor_playback_observation_projection_at(observed_at, engine_now);
        }
        self.capture_playback_evidence();
        changed
    }

    fn audio_playback_mode(&self) -> AudioPlaybackMode {
        let snapshot = self.playback_engine.snapshot();
        audio_playback_mode_for_transport(snapshot.state, snapshot.rate)
    }

    /// Current authoritative Clock Master exposed to diagnostics/UI adapters.
    pub fn playback_clock_master(&self) -> Option<mondrian_playback::ClockMaster> {
        self.playback_engine.snapshot().clock_master
    }

    /// Current authoritative transport snapshot exposed to qualification
    /// harnesses when a clock invariant fails.
    #[cfg(test)]
    pub(crate) fn playback_diagnostic_snapshot(&self) -> mondrian_playback::PlaybackSnapshot {
        self.playback_engine.snapshot()
    }

    /// Identity of the current contiguous Playback Session.
    ///
    /// Preview execution uses this to retain forward work across ordinary
    /// frame advances while still invalidating it atomically on seek, stop,
    /// restart, or another transport discontinuity.
    pub(crate) fn playback_epoch(&self) -> mondrian_playback::PlaybackEpoch {
        self.playback_engine.snapshot().epoch
    }

    /// Minimal current transport identity consumed by Preview execution.
    pub(crate) fn preview_transport_intent(
        &self,
    ) -> crate::app::playback_preview::PreviewTransportIntent {
        crate::app::playback_preview::PreviewTransportIntent::new(
            self.is_playing(),
            self.is_playback_priming(),
            self.playback_epoch(),
        )
    }

    /// Runtime-only Viewer scale selected by the Playback Quality Policy.
    pub fn playback_preview_resolution_scale(&self) -> PreviewResolutionScale {
        let playback_scale = if self.is_playing() {
            self.playback_engine.snapshot().preview_scale
        } else {
            PreviewResolutionScale::Full
        };
        let resource_scale = self.execution_resource_decision().preview.minimum_runtime_scale;
        if resource_scale.dimension_divisor() > playback_scale.dimension_divisor() {
            resource_scale
        } else {
            playback_scale
        }
    }

    /// Project the current Frame Demand deadline into the production monotonic
    /// domain at the exact sampling instant used by a Preview Adapter.
    ///
    /// The projected Adapter deadline includes the demand's bounded
    /// late-presentation grace so decode and GPU work that lands inside the
    /// grace window is still handed off for a degraded presentation instead of
    /// being dropped as already-late. Presentation classification itself stays
    /// on the exact [`FramePresentationTicket`] deadline.
    pub fn playback_frame_deadline_at(&self, sampled_at: Instant) -> Option<Instant> {
        let demand = self.playback_engine.pending_frame_demand()?;
        self.project_playback_work_deadline(demand, sampled_at)
    }

    /// Renew only the persistent still obligation after a native output replacement.
    pub(crate) fn renew_still_frame_demand_after_output_retirement(
        &mut self,
    ) -> Result<Option<mondrian_playback::FrameDemandIdentity>, mondrian_playback::PlaybackError>
    {
        let observed_at = Instant::now();
        let timestamp = self
            .playback_timestamp_for_observation(observed_at)?
            .max(self.playback_engine.monotonic_high_water());
        let demand = self
            .playback_engine
            .renew_still_frame_demand_after_output_retirement(timestamp)?;
        if demand.is_some() {
            self.reanchor_playback_observation_projection_at(observed_at, timestamp);
            self.capture_playback_evidence();
        }
        Ok(demand.map(|demand| demand.identity()))
    }

    /// Reissue the exact current playback picture against one bounded recovery deadline.
    #[cfg_attr(not(any(test, feature = "validation")), allow(dead_code))]
    pub(crate) fn reissue_current_frame_demand_for_recovery_until(
        &mut self,
        recovery_deadline: Instant,
    ) -> Result<mondrian_playback::FrameDemandIdentity, mondrian_playback::PlaybackError> {
        self.reissue_current_frame_demand_for_recovery_at(Instant::now(), recovery_deadline)
    }

    #[cfg_attr(not(any(test, feature = "validation")), allow(dead_code))]
    fn reissue_current_frame_demand_for_recovery_at(
        &mut self,
        observed_at: Instant,
        recovery_deadline: Instant,
    ) -> Result<mondrian_playback::FrameDemandIdentity, mondrian_playback::PlaybackError> {
        let remaining = recovery_deadline
            .checked_duration_since(observed_at)
            .filter(|remaining| !remaining.is_zero())
            .ok_or(mondrian_playback::PlaybackError::InvalidRecoveryFrameDemand)?;
        let observed_timestamp = self
            .playback_timestamp_for_observation(observed_at)?
            .max(self.playback_engine.monotonic_high_water());
        let engine_deadline = observed_timestamp.checked_add(remaining)?;
        let demand = self
            .playback_engine
            .reissue_current_frame_demand_for_recovery(observed_timestamp, engine_deadline)?;
        let engine_now = self.playback_engine.monotonic_high_water();
        self.reanchor_playback_observation_projection_at(observed_at, engine_now);
        self.capture_playback_evidence();
        Ok(demand.identity())
    }

    /// Read the original Priming work budget after its presentation ticket is consumed.
    pub(crate) fn playback_priming_work_deadline_at(&self, sampled_at: Instant) -> Option<Instant> {
        let snapshot = self.playback_engine.snapshot();
        if snapshot.state != mondrian_playback::TransportState::Priming {
            return None;
        }
        let demand = self.playback_engine.frame_demand()?;
        if demand.epoch != snapshot.epoch
            || demand.quality_revision != snapshot.quality_revision
            || demand.target.frame != snapshot.position.frame
        {
            return None;
        }
        self.project_playback_work_deadline(demand, sampled_at)
    }

    fn project_playback_work_deadline(
        &self,
        demand: mondrian_playback::FrameDemand,
        sampled_at: Instant,
    ) -> Option<Instant> {
        let deadline = demand.deadline?;
        let sampled_timestamp = self
            .playback_timestamp_for_observation(sampled_at)
            .ok()?
            .max(self.playback_engine.monotonic_high_water());
        let target = deadline
            .duration_since_origin()
            .checked_add(Duration::from_nanos(demand.late_presentation_grace_ns))?;
        let sampled = sampled_timestamp.duration_since_origin();
        if let Some(remaining) = target.checked_sub(sampled) {
            sampled_at.checked_add(remaining)
        } else {
            // Preserve an expired instant instead of renewing late grace.
            sampled_at.checked_sub(sampled.checked_sub(target)?)
        }
    }

    /// Identity preview adapters may return only while the current demand still
    /// accepts a terminal presentation/decode observation.
    pub fn pending_playback_frame_demand_identity(
        &self,
    ) -> Option<mondrian_playback::FrameDemandIdentity> {
        self.playback_engine.pending_frame_demand().map(|demand| demand.identity())
    }

    /// Create exact authority for a Presentation Adapter to finish the current demand.
    pub fn playback_frame_presentation_ticket(
        &self,
        quality: FramePresentationQuality,
    ) -> Option<FramePresentationTicket> {
        self.playback_engine
            .pending_frame_demand()
            .map(|demand| FramePresentationTicket::for_demand(demand, quality))
    }

    fn frame_presentation_delivery_kind_at_timestamp(
        &self,
        ticket: FramePresentationTicket,
        completion_timestamp: MonotonicTimestamp,
    ) -> Option<FrameDeliveryKind> {
        self.playback_engine
            .frame_presentation_delivery_kind(ticket, completion_timestamp)
            .ok()
            .flatten()
    }

    /// Atomically commit one prepared output and its exact presentation ticket.
    ///
    /// All fallible or blocking preparation must happen before this call. The
    /// commit timestamp is sampled inside this seam, after preparation and
    /// immediately before terminal Playback acceptance. Only an accepted
    /// presentable ticket (or the proven absence of any demand) runs the
    /// bounded, infallible visibility commit. Late, stale, and rejected
    /// publications therefore cannot become current and never require
    /// best-effort rollback.
    pub(crate) fn finalize_frame_presentation<C: FnOnce()>(
        &mut self,
        ticket: Option<FramePresentationTicket>,
        publication: FramePresentationPublication<C>,
    ) -> FramePresentationDisposition {
        self.finalize_frame_presentation_at(ticket, Instant::now(), publication)
    }

    /// Complete a demand whose exact physical artifact was already visible at
    /// or before the supplied observation instant.
    ///
    /// This narrow seam is only valid for an exact prepared successor or
    /// current-plan reuse that aliases the continuously retained physical
    /// output. The commit may synchronize semantic ownership metadata, but it
    /// must not replace pixels or perform any fallible work. If semantic proof
    /// finishes after the presentation deadline, the already-visible artifact
    /// is conservatively classified at the deadline while terminal observation
    /// retains the real current monotonic timestamp. A distinct prepared
    /// buffer must use ordinary presentation completion at its real
    /// visibility-commit instant.
    pub(crate) fn finalize_already_visible_frame_presentation<C: FnOnce()>(
        &mut self,
        ticket: Option<FramePresentationTicket>,
        observed_at: Instant,
        publication: FramePresentationPublication<C>,
    ) -> FramePresentationDisposition {
        let Some(ticket) = ticket else {
            return self.finalize_frame_presentation_at(None, observed_at, publication);
        };
        let observed_timestamp = match self.playback_timestamp_for_observation(observed_at) {
            Ok(timestamp) => timestamp.max(self.playback_engine.monotonic_high_water()),
            Err(error) => {
                tracing::warn!(%error, "rejected already-visible frame publication with an invalid observation timestamp");
                return FramePresentationDisposition::LostAuthority;
            }
        };
        if self.pending_playback_frame_demand_identity() != Some(ticket.identity()) {
            return FramePresentationDisposition::LostAuthority;
        }
        let visibility_timestamp = ticket.deadline().map_or(observed_timestamp, |deadline| {
            observed_timestamp.min(deadline)
        });
        let kind = ticket.delivery_kind_at(visibility_timestamp);
        if !matches!(kind, FrameDeliveryKind::Ready | FrameDeliveryKind::Degraded) {
            return FramePresentationDisposition::LostAuthority;
        }
        let FramePresentationPublication::Prepared(commit) = publication else {
            return FramePresentationDisposition::OutputRejected;
        };
        let delivery = FrameDeliveryCandidate::for_demand(ticket.identity(), kind)
            .complete_at(observed_timestamp);
        let applied = self.observe_frame_delivery_at_wall(delivery, observed_at);
        if !applied.accepted {
            return FramePresentationDisposition::LostAuthority;
        }
        trace_non_ready_frame_presentation(
            ticket,
            visibility_timestamp,
            "already_visible",
            delivery,
        );
        commit();
        FramePresentationDisposition::Presented(FramePresentationCompletion {
            delivery,
            transport_changed: applied.snapshot_changed,
        })
    }

    fn finalize_frame_presentation_at<C: FnOnce()>(
        &mut self,
        ticket: Option<FramePresentationTicket>,
        committed_at: Instant,
        publication: FramePresentationPublication<C>,
    ) -> FramePresentationDisposition {
        let Some(ticket) = ticket else {
            // A terminal Failed/Canceled/Late observation consumes ticket
            // authority but does not erase the Engine's bound demand. An
            // unbound publication must never overwrite Viewer output while
            // any demand identity still owns the current transport frame.
            if self.playback_engine.frame_demand().is_some() {
                return FramePresentationDisposition::LostAuthority;
            }
            return match publication {
                FramePresentationPublication::Prepared(commit) => {
                    commit();
                    FramePresentationDisposition::NoDemand
                }
                FramePresentationPublication::Rejected => {
                    FramePresentationDisposition::OutputRejected
                }
            };
        };
        let completion_timestamp = match self.playback_timestamp_for_observation(committed_at) {
            Ok(timestamp) => timestamp.max(self.playback_engine.monotonic_high_water()),
            Err(error) => {
                tracing::warn!(%error, "rejected frame publication with an invalid presentation timestamp");
                return FramePresentationDisposition::LostAuthority;
            }
        };
        let Some(kind) =
            self.frame_presentation_delivery_kind_at_timestamp(ticket, completion_timestamp)
        else {
            return FramePresentationDisposition::LostAuthority;
        };
        if kind == FrameDeliveryKind::Late {
            return self
                .complete_frame_presentation_at_timestamp(
                    ticket,
                    committed_at,
                    completion_timestamp,
                )
                .filter(|completion| {
                    completion.delivery().identity() == ticket.identity()
                        && completion.delivery().kind() == FrameDeliveryKind::Late
                })
                .map_or(FramePresentationDisposition::LostAuthority, |completion| {
                    trace_non_ready_frame_presentation(
                        ticket,
                        completion_timestamp,
                        "new_output",
                        completion.delivery(),
                    );
                    FramePresentationDisposition::DroppedLate(completion)
                });
        }
        if !matches!(kind, FrameDeliveryKind::Ready | FrameDeliveryKind::Degraded) {
            return FramePresentationDisposition::LostAuthority;
        }
        let FramePresentationPublication::Prepared(commit) = publication else {
            return FramePresentationDisposition::OutputRejected;
        };
        let Some(completion) = self.complete_frame_presentation_at_timestamp(
            ticket,
            committed_at,
            completion_timestamp,
        ) else {
            return FramePresentationDisposition::LostAuthority;
        };
        if completion.delivery().identity() != ticket.identity()
            || completion.delivery().kind() != kind
        {
            return FramePresentationDisposition::LostAuthority;
        }
        trace_non_ready_frame_presentation(
            ticket,
            completion_timestamp,
            "new_output",
            completion.delivery(),
        );
        commit();
        FramePresentationDisposition::Presented(completion)
    }

    #[cfg(test)]
    pub(crate) fn finalize_frame_presentation_at_for_test<C: FnOnce()>(
        &mut self,
        ticket: Option<FramePresentationTicket>,
        committed_at: Instant,
        publication: FramePresentationPublication<C>,
    ) -> FramePresentationDisposition {
        self.finalize_frame_presentation_at(ticket, committed_at, publication)
    }

    /// Reject already-expired work before an Adapter records or submits GPU
    /// commands.
    ///
    /// Adapters must still call [`Self::finalize_frame_presentation`] after
    /// actual completion because a ticket that is current here can cross its
    /// deadline while GPU work is in flight.
    pub(crate) fn preflight_frame_presentation(
        &mut self,
        ticket: Option<FramePresentationTicket>,
        observed_at: Instant,
    ) -> FramePresentationPreflight {
        let Some(ticket) = ticket else {
            return if self.playback_engine.frame_demand().is_some() {
                FramePresentationPreflight::LostAuthority
            } else {
                FramePresentationPreflight::MaySubmit
            };
        };
        let observed_timestamp = match self.playback_timestamp_for_observation(observed_at) {
            Ok(timestamp) => timestamp.max(self.playback_engine.monotonic_high_water()),
            Err(error) => {
                tracing::warn!(%error, "rejected frame preflight with an invalid presentation timestamp");
                return FramePresentationPreflight::LostAuthority;
            }
        };
        if self.pending_playback_frame_demand_identity() != Some(ticket.identity()) {
            return FramePresentationPreflight::LostAuthority;
        }
        // Preparation does not publish pixels. A refreshed clock observation
        // may reduce phase uncertainty before visibility, so only the carried
        // expiry can terminally reject work here. Final publication still
        // checks both the deadline and the live phase bound.
        let kind = ticket.delivery_kind_at(observed_timestamp);
        if kind != FrameDeliveryKind::Late {
            return FramePresentationPreflight::MaySubmit;
        }
        self.complete_frame_presentation_at_timestamp(ticket, observed_at, observed_timestamp)
            .filter(|completion| {
                completion.delivery().identity() == ticket.identity()
                    && completion.delivery().kind() == FrameDeliveryKind::Late
            })
            .map_or(
                FramePresentationPreflight::LostAuthority,
                FramePresentationPreflight::DroppedLate,
            )
    }

    /// Preflight the currently pending demand before building a Viewer
    /// candidate. Presentation quality cannot affect an already-late result,
    /// so a Ready ticket is sufficient for this early rejection seam.
    pub(crate) fn preflight_pending_frame_presentation(
        &mut self,
        observed_at: Instant,
    ) -> FramePresentationPreflight {
        let ticket = self.playback_frame_presentation_ticket(FramePresentationQuality::Ready);
        self.preflight_frame_presentation(ticket, observed_at)
    }

    /// Complete a presentation against the demand's final deadline using the
    /// monotonic-runtime/Playback timestamp mapping owned by the app Adapter.
    ///
    /// Returns the accepted terminal delivery with its authoritative
    /// Ready/Degraded/Late classification. `None` means the ticket lost
    /// authority before completion or the Playback Engine rejected it.
    pub fn complete_frame_presentation(
        &mut self,
        ticket: FramePresentationTicket,
        completed_at: Instant,
    ) -> Option<FramePresentationCompletion> {
        let completion_timestamp = self
            .playback_timestamp_for_observation(completed_at)
            .ok()?
            .max(self.playback_engine.monotonic_high_water());
        self.complete_frame_presentation_at_timestamp(ticket, completed_at, completion_timestamp)
    }

    fn complete_frame_presentation_at_timestamp(
        &mut self,
        ticket: FramePresentationTicket,
        completed_at: Instant,
        completion_timestamp: MonotonicTimestamp,
    ) -> Option<FramePresentationCompletion> {
        let kind =
            self.frame_presentation_delivery_kind_at_timestamp(ticket, completion_timestamp)?;
        let delivery = FrameDeliveryCandidate::for_demand(ticket.identity(), kind)
            .complete_at(completion_timestamp);
        let applied = self.observe_frame_delivery_at_wall(delivery, completed_at);
        applied.accepted.then_some(FramePresentationCompletion {
            delivery,
            transport_changed: applied.snapshot_changed,
        })
    }

    /// Bind a timestamp-free terminal candidate at the App observation seam.
    ///
    /// Preview workers may classify failure/cancellation policy, but only the
    /// App owns the wall-clock to Playback timestamp mapping. The candidate is
    /// therefore not terminal authority until this method observes it.
    pub(crate) fn observe_frame_delivery_candidate(
        &mut self,
        candidate: FrameDeliveryCandidate,
        observed_at: Instant,
    ) -> bool {
        let receipt = self.observe_frame_delivery_candidate_with_receipt(candidate, observed_at);
        receipt.accepted() && receipt.transport_changed()
    }

    /// Apply a timestamp-free terminal candidate and retain acceptance even
    /// when consuming its demand leaves the public Transport snapshot equal.
    pub(crate) fn observe_frame_delivery_candidate_with_receipt(
        &mut self,
        candidate: FrameDeliveryCandidate,
        observed_at: Instant,
    ) -> FrameDeliveryCandidateReceipt {
        let observed_timestamp = match self.playback_timestamp_for_observation(observed_at) {
            Ok(timestamp) => timestamp.max(self.playback_engine.monotonic_high_water()),
            Err(error) => {
                tracing::warn!(%error, ?candidate, "rejected Frame Delivery candidate with an invalid observation timestamp");
                return FrameDeliveryCandidateReceipt { accepted: false, transport_changed: false };
            }
        };
        let applied = self
            .observe_frame_delivery_at_wall(candidate.complete_at(observed_timestamp), observed_at);
        FrameDeliveryCandidateReceipt {
            accepted: applied.accepted,
            transport_changed: applied.snapshot_changed,
        }
    }

    fn observe_frame_delivery_at_wall(
        &mut self,
        delivery: FrameDelivery,
        observed_at: Instant,
    ) -> AppliedFrameDelivery {
        let completed_at = delivery.completed_at();
        let engine_high_water = self.playback_engine.monotonic_high_water();
        if completed_at < engine_high_water {
            tracing::warn!(
                ?delivery,
                ?engine_high_water,
                "rejected Viewer Frame Delivery older than the Engine high-water mark"
            );
            return AppliedFrameDelivery { accepted: false, snapshot_changed: false };
        }
        let before = self.playback_engine.snapshot();
        let application = match self.playback_engine.observe_frame_delivery(delivery) {
            Ok(application) => application,
            Err(error) => {
                tracing::warn!(%error, ?delivery, "rejected Viewer Frame Delivery");
                return AppliedFrameDelivery { accepted: false, snapshot_changed: false };
            }
        };
        let accepted = application.accepted();
        if accepted && application.delivery().kind() != FrameDeliveryKind::Ready {
            tracing::debug!(
                delivery = ?application.delivery(),
                demand = ?application.demand(),
                clock_phase = ?application.clock_phase(),
                transport_before = ?application.transport_state_before(),
                "Engine accepted a non-Ready Frame Delivery"
            );
        }
        let after = application.snapshot();
        if let Err(error) = self.playback_evidence.observe_delivery(application) {
            tracing::warn!(%error, "rejected Playback Evidence Frame Delivery");
        }
        self.capture_playback_evidence();
        self.trace_playback_preview_scale_change("frame_delivery", before, after);
        if accepted {
            self.reanchor_playback_observation_projection_at(observed_at, completed_at);
        }
        AppliedFrameDelivery { accepted, snapshot_changed: after != before }
    }

    fn reanchor_playback_observation_projection(&mut self, observed_at: Instant) {
        self.reanchor_playback_observation_projection_at(
            observed_at,
            self.playback_engine.monotonic_high_water(),
        );
    }

    fn reanchor_playback_observation_projection_at(
        &mut self,
        observed_at: Instant,
        timestamp: MonotonicTimestamp,
    ) {
        self.playback_observation_instant_anchor = observed_at;
        self.playback_observation_time_anchor = timestamp;
    }

    pub(super) fn playback_timestamp_for_observation(
        &self,
        observed_at: Instant,
    ) -> Result<MonotonicTimestamp, mondrian_playback::PlaybackError> {
        let elapsed = observed_at
            .checked_duration_since(self.playback_observation_instant_anchor)
            .ok_or(mondrian_playback::PlaybackError::NonMonotonicTimestamp)?;
        self.playback_observation_time_anchor.checked_add(elapsed)
    }

    /// Feed one terminal Viewer observation into the authoritative Playback Session.
    pub fn observe_viewer_frame_delivery(&mut self, kind: FrameDeliveryKind) -> bool {
        let before = self.playback_engine.snapshot();
        let Some(demand) = self.playback_engine.frame_demand() else {
            return false;
        };
        let changed = self.observe_frame_delivery_candidate(
            FrameDeliveryCandidate::for_demand(demand.identity(), kind),
            Instant::now(),
        );
        changed || self.playback_engine.snapshot() != before
    }

    fn playback_timeline_binding(
        &self,
        end_frame: i64,
    ) -> Result<mondrian_playback::PlaybackTimelineBinding, mondrian_playback::PlaybackError> {
        let sequence_revision =
            self.viewer_sequence().map_or(0, |sequence| sequence.revision.get());
        mondrian_playback::PlaybackTimelineBinding::new(
            self.viewer_sequence().map(|sequence| sequence.id),
            sequence_revision,
            self.playback_time_base(),
            end_frame,
        )
    }

    pub fn in_point_frame(&self) -> mondrian_core::Result<i64> {
        let Some(sequence) = self.active_sequence() else {
            return Ok(0);
        };
        Ok(sequence
            .in_point()
            .to_frame_position(sequence.settings.frame_rate, FrameRounding::Floor)?
            .frame)
    }

    pub fn out_point_frame(&self) -> mondrian_core::Result<Option<i64>> {
        let Some(sequence) = self.active_sequence() else {
            return Ok(None);
        };
        sequence
            .out_point()
            .map(|time| {
                time.to_frame_position(sequence.settings.frame_rate, FrameRounding::Floor)
                    .map(|position| position.frame)
            })
            .transpose()
            .map_err(Into::into)
    }
}

/// Preserve the owner-issued ticket and real terminal timestamp when a
/// presentation misses its contract. This diagnostic never reclassifies a
/// delivery or supplies timing authority to an Adapter.
fn trace_non_ready_frame_presentation(
    ticket: FramePresentationTicket,
    classified_at: MonotonicTimestamp,
    publication_origin: &'static str,
    delivery: FrameDelivery,
) {
    if delivery.kind() != FrameDeliveryKind::Ready {
        tracing::debug!(
            target: "mondrian_app::frame_presentation",
            ?ticket,
            ?classified_at,
            carried_kind = ?ticket.delivery_kind_at(classified_at),
            ?delivery,
            publication_origin,
            "accepted non-Ready presentation timing"
        );
    }
}

// Deterministic test driver for the original App/Media processing boundary.
// Native/UI/device scheduling policy remains in the public pump; callers must
// separately reject holds, recovery and substituted PCM in their finite gate.
#[cfg(test)]
pub(super) fn poll_audio_playback_at_for_test(
    state: &mut AppState,
    observed_at: Instant,
    observe_clock: bool,
) -> mondrian_core::Result<AudioPlaybackSnapshot> {
    let timestamp = state
        .playback_timestamp_for_observation(observed_at)
        .map_err(|error| transport_action_error("test_audio_poll", error))?
        .max(state.playback_engine.monotonic_high_water());
    let anchor =
        state.authoritative_audio_anchor(&state.playback_engine, timestamp, "test_audio_poll")?;
    let mode = state.audio_playback_mode();
    let poll = state
        .audio_playback
        .poll(mode, anchor)
        .map_err(|error| transport_action_error("test_audio_poll", error))?;
    for event in poll.events {
        state.handle_audio_playback_event(event, observed_at)?;
    }
    if observe_clock {
        state.observe_audio_output_clock(poll.snapshot, observed_at)?;
    }
    Ok(poll.snapshot)
}

fn audio_playback_mode_for_transport(
    state: TransportState,
    rate: PlaybackRate,
) -> AudioPlaybackMode {
    if !rate.supports_realtime_audio() {
        return AudioPlaybackMode::Idle;
    }
    match state {
        TransportState::Priming | TransportState::HoldingForNativeAudioControl => {
            AudioPlaybackMode::Preroll
        }
        TransportState::Playing | TransportState::Recovering => AudioPlaybackMode::Consume,
        TransportState::Stopped
        | TransportState::Paused
        | TransportState::Ended
        | TransportState::Blocked => AudioPlaybackMode::Idle,
    }
}

fn compile_audio_author_closure(
    root: &Sequence,
    sequences: &[Sequence],
    audition: mondrian_audio::AudioAuditionOverlay,
) -> mondrian_core::Result<mondrian_audio::AudioDependencyClosure> {
    let output_id =
        root.audio_program.outputs.first().map(|output| output.id).ok_or_else(|| {
            transport_action_error("audio_author_binding", "Sequence has no Program Output")
        })?;
    let request = mondrian_audio::AudioCompileRequest { output_id, audition };
    mondrian_audio::compile_full_audio_dependency_closure(root, sequences, request)
        .map_err(|error| transport_action_error("audio_author_binding", error))
}

fn transport_action_error(
    action: &str,
    reason: impl std::fmt::Display,
) -> mondrian_core::MondrianError {
    mondrian_core::MondrianError::ActionNotExecuted {
        action: action.to_owned(),
        reason: reason.to_string(),
    }
}

fn clamp_playback_wake_delay(delay: Duration) -> Duration {
    delay.min(MAX_PLAYBACK_WAKE_DELAY)
}

fn duration_sample_frames_ceil(
    duration: Duration,
    sample_rate: AudioSampleRate,
) -> Result<u64, mondrian_playback::PlaybackError> {
    let numerator = duration
        .as_nanos()
        .checked_mul(u128::from(sample_rate.hz()))
        .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
    let quotient = numerator / 1_000_000_000;
    let remainder = numerator % 1_000_000_000;
    u64::try_from(
        quotient
            .checked_add(u128::from(remainder != 0))
            .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?,
    )
    .map_err(|_| mondrian_playback::PlaybackError::TransportArithmeticOverflow)
}

fn sample_frames_duration_ceil(
    frames: u64,
    sample_rate: AudioSampleRate,
) -> Result<Duration, mondrian_playback::PlaybackError> {
    let numerator = u128::from(frames)
        .checked_mul(1_000_000_000)
        .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
    let denominator = u128::from(sample_rate.hz());
    let nanos = (numerator / denominator)
        .checked_add(u128::from(numerator % denominator != 0))
        .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
    let seconds = nanos / 1_000_000_000;
    let subsecond_nanos = nanos % 1_000_000_000;
    Ok(Duration::new(
        u64::try_from(seconds)
            .map_err(|_| mondrian_playback::PlaybackError::TransportArithmeticOverflow)?,
        u32::try_from(subsecond_nanos)
            .map_err(|_| mondrian_playback::PlaybackError::TransportArithmeticOverflow)?,
    ))
}

fn age_audio_output_snapshot(
    mut snapshot: RealtimeAudioOutputSnapshot,
    elapsed: Duration,
) -> Result<RealtimeAudioOutputSnapshot, mondrian_playback::PlaybackError> {
    if elapsed.is_zero() {
        return Ok(snapshot);
    }
    snapshot.last_callback_age = snapshot
        .last_callback_age
        .map(|age| {
            age.checked_add(elapsed)
                .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)
        })
        .transpose()?;
    snapshot.active_duration = snapshot
        .active_duration
        .map(|duration| {
            duration
                .checked_add(elapsed)
                .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)
        })
        .transpose()?;
    Ok(snapshot)
}

fn audio_device_clock_observation(
    snapshot: RealtimeAudioOutputSnapshot,
    epoch: mondrian_playback::PlaybackEpoch,
    observed_at: MonotonicTimestamp,
    already_audio_master: bool,
    media_anchor: AudioSamplePosition,
    activation_preroll_satisfied: bool,
    terminal_frozen: bool,
) -> Result<AudioDeviceClockObservation, mondrian_playback::PlaybackError> {
    let sample_rate = AudioSampleRate::new(snapshot.contract.sample_rate)
        .map_err(|_| mondrian_playback::PlaybackError::InvalidAudioSampleRate)?;
    if media_anchor.rate() != sample_rate {
        return Err(mondrian_playback::PlaybackError::MismatchedAudioSampleRate);
    }
    if media_anchor.sample() < 0 {
        return Err(mondrian_playback::PlaybackError::InvalidAudioClockPosition);
    }
    let callback_period_frames = u64::from(snapshot.last_callback_frames);
    let callback_age_frames = snapshot
        .last_callback_age
        .map(|age| duration_sample_frames_ceil(age, sample_rate))
        .transpose()?;
    let freshness_frame_limit = callback_period_frames
        .checked_mul(3)
        .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
    let callback_fresh = snapshot.last_callback_age.is_some_and(|age| {
        age <= AUDIO_CALLBACK_STALE_AFTER
            && callback_age_frames.is_some_and(|frames| frames <= freshness_frame_limit)
    });
    // Activation-wide callback count and the host monotonic clock are two
    // independent physical clocks. Their ordinary ppm drift accumulates for
    // the lifetime of a stream, so this absolute comparison is valid only for
    // initial admission. Once AudioDevice owns the clock, PlaybackEngine
    // validates every adjacent observation against its retained device anchor,
    // including monotonic consumed frames, elapsed-time rate and uncertainty.
    let callback_position_plausible = terminal_frozen
        || already_audio_master
        || match (snapshot.active_duration, snapshot.last_callback_age) {
            (Some(active_duration), Some(callback_age)) => {
                let observed_span = active_duration
                    .checked_add(callback_age.min(AUDIO_CALLBACK_STALE_AFTER))
                    .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
                let maximum_consumed_frames =
                    duration_sample_frames_ceil(observed_span, sample_rate)?
                        .checked_add(callback_period_frames)
                        .ok_or(mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
                snapshot.active_callback_consumed_frames <= maximum_consumed_frames
            }
            _ => false,
        };
    let stream_available = terminal_frozen || (snapshot.active && !snapshot.stream_failed);
    let reported_playback_delay = snapshot.last_callback_playback_delay;
    let playback_delay = reported_playback_delay
        .map(Ok)
        .unwrap_or_else(|| sample_frames_duration_ceil(callback_period_frames, sample_rate))?;
    let remaining_playback_delay = snapshot
        .last_callback_age
        .map_or(Duration::ZERO, |age| playback_delay.saturating_sub(age));
    let estimated_latency_frames = u32::try_from(duration_sample_frames_ceil(
        remaining_playback_delay,
        sample_rate,
    )?)
    .map_err(|_| mondrian_playback::PlaybackError::TransportArithmeticOverflow)?;
    // Callback consumption names frames accepted by the host, not frames that
    // have necessarily crossed the device boundary. Until consumption covers
    // the remaining host-reported playback delay, the effective device
    // position would be negative relative to this activation interval. Keep
    // Synthetic authority instead of clamping or publishing a false position.
    let effective_position_available =
        snapshot.active_callback_consumed_frames >= u64::from(estimated_latency_frames);
    let usable = stream_available
        && snapshot.callback_count > 0
        && callback_period_frames > 0
        && snapshot.active_callback_consumed_frames > 0
        && snapshot.active_callback_consumed_frames <= snapshot.callback_consumed_frames
        && effective_position_available
        && callback_fresh
        && callback_position_plausible
        && (already_audio_master || activation_preroll_satisfied);
    let uncertainty_frames = match callback_age_frames {
        Some(frames) => {
            // A host playback timestamp already projects the consumed counter
            // through callback age via `remaining_playback_delay`; counting
            // that age again would duplicate the same uncertainty. Native
            // clocks publish query and quantization uncertainty. Portable
            // callbacks publish their complete callback span. With no host
            // delay, stale callback age remains the only bound.
            let bounded_frames = if let Some(delay) = reported_playback_delay {
                // Projection stops at the submitted tail. Beyond that instant,
                // a missing callback again leaves an unobserved span.
                let unobserved_age =
                    snapshot.last_callback_age.unwrap_or_default().saturating_sub(delay);
                let reported_uncertainty_frames = snapshot
                    .last_callback_playback_delay_uncertainty
                    .map(|uncertainty| duration_sample_frames_ceil(uncertainty, sample_rate))
                    .transpose()?
                    .unwrap_or(callback_period_frames);
                reported_uncertainty_frames
                    .max(duration_sample_frames_ceil(unobserved_age, sample_rate)?)
            } else {
                frames.max(callback_period_frames)
            };
            u32::try_from(bounded_frames)
                .map_err(|_| mondrian_playback::PlaybackError::TransportArithmeticOverflow)?
        }
        None => u32::MAX,
    };
    Ok(AudioDeviceClockObservation {
        epoch,
        stream_generation: snapshot.stream_generation,
        sample_rate: snapshot.contract.sample_rate,
        consumed_frames: snapshot.active_callback_consumed_frames,
        media_anchor,
        observed_at,
        grade: AudioClockObservationGrade::CallbackConsumptionEstimate,
        estimated_latency_frames,
        uncertainty_frames,
        clock_offset_ns: snapshot.last_callback_clock_offset_ns,
        underrun_frames: snapshot.underrun_frames(),
        state: if usable {
            AudioDeviceClockState::Running
        } else if stream_available {
            AudioDeviceClockState::Uncertain
        } else {
            AudioDeviceClockState::Unavailable
        },
    })
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use super::*;

    mod native_process_author_contracts {
        include!("native_process_author_contracts.rs");
    }

    fn tt(frame: i64, time_base: mondrian_core::Rational) -> mondrian_core::TimelineTime {
        let numerator = frame.checked_mul(time_base.num).expect("test time fits i64");
        mondrian_core::TimelineTime::new(numerator, time_base.den).expect("valid test time")
    }

    fn state_with_sequence(duration_frames: i64) -> AppState {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("playback");
        let tb = sequence.time_base();
        let clip = Clip::new_solid_color(
            AssetId::new(),
            Color::from_rgba8(255, 0, 0, 255),
            tt(0, tb),
            tt(duration_frames, tb),
        )
        .expect("valid clip");
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        state.test_set_active_sequence(sequence.id);
        state.test_set_default_sequence(sequence.id);
        state.test_set_sequences(vec![sequence.clone()]);
        state.test_set_sequence(Some(sequence));
        state
    }

    pub(in crate::app) fn current_playback_ready_at(state: &mut AppState, observed_at: Instant) {
        let demand = state
            .playback_engine
            .frame_demand()
            .map(|demand| demand.identity())
            .expect("actual current headless video demand");
        assert!(!state.observe_frame_delivery_candidate(
            FrameDeliveryCandidate::for_demand(demand, FrameDeliveryKind::Ready),
            observed_at
        ));
        let demand = state
            .playback_engine
            .frame_demand()
            .map(|demand| demand.identity())
            .expect("current frame demand after Ready");
        assert!(state.observe_video_preroll_at_wall(
            demand,
            0,
            0,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            observed_at
        ));
    }

    pub(in crate::app) fn play_ready(state: &mut AppState) {
        state.play().expect("play");
        assert!(!state.observe_viewer_frame_delivery(FrameDeliveryKind::Ready));
        let demand = state
            .playback_engine
            .frame_demand()
            .map(|demand| demand.identity())
            .expect("frame demand after play");
        let observed_at = state.playback_observation_instant_anchor;
        assert!(state.observe_video_preroll_at_wall(
            demand,
            0,
            0,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            observed_at
        ));
        assert_eq!(
            state.advance_playback_clock(Duration::ZERO).status,
            PlaybackAdvanceStatus::WaitingForFrame,
            "the first Window clock sample adopts preroll's monotonic high-water mark"
        );
    }

    fn observe_current_frame_delivery_at_projection(
        state: &mut AppState,
        kind: FrameDeliveryKind,
    ) -> bool {
        let identity =
            state.pending_playback_frame_demand_identity().expect("pending Frame Demand");
        state.observe_frame_delivery_candidate(
            FrameDeliveryCandidate::for_demand(identity, kind),
            state.playback_observation_instant_anchor,
        )
    }

    fn live_audio_fixture(seconds: u32) -> (AppState, tempfile::TempDir, TrackId) {
        use std::io::Write;
        let root = tempfile::tempdir().expect("audio fixture directory");
        let path = root.path().join("tone.wav");
        let data_bytes = seconds * 48_000_u32 * 2 * 4;
        let mut wave = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        wave.write_all(b"RIFF").unwrap();
        wave.write_all(&(36 + data_bytes).to_le_bytes()).unwrap();
        wave.write_all(b"WAVEfmt ").unwrap();
        wave.write_all(&16_u32.to_le_bytes()).unwrap();
        wave.write_all(&3_u16.to_le_bytes()).unwrap();
        wave.write_all(&2_u16.to_le_bytes()).unwrap();
        wave.write_all(&48_000_u32.to_le_bytes()).unwrap();
        wave.write_all(&384_000_u32.to_le_bytes()).unwrap();
        wave.write_all(&8_u16.to_le_bytes()).unwrap();
        wave.write_all(&32_u16.to_le_bytes()).unwrap();
        wave.write_all(b"data").unwrap();
        wave.write_all(&data_bytes.to_le_bytes()).unwrap();
        for frame in 0..seconds * 48_000 {
            let sample = 0.05 * (std::f32::consts::TAU * 440.0 * frame as f32 / 48_000.0).sin();
            for _ in 0..2 {
                wave.write_all(&sample.to_le_bytes()).unwrap();
            }
        }
        drop(wave);
        let library = AssetLibrary::open(root.path().join("library")).unwrap();
        let asset = library
            .commit_media_probe(
                mondrian_assets::AssetMediaProbeCandidate::new(
                    path.clone(),
                    mondrian_core::MediaFileFingerprint::capture(&path),
                    mondrian_media::probe_media_info(&path).unwrap(),
                )
                .unwrap(),
                None,
            )
            .unwrap();
        let mut sequence = Sequence::new("live audio");
        let track_id = sequence.audio_tracks[0].id;
        sequence
            .add_media_audio_clip(
                track_id,
                mondrian_timeline::Clip::new(
                    asset,
                    TimelineTime::ZERO,
                    TimelineTime::new(i64::from(seconds), 1).unwrap(),
                )
                .unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(library));
        (state, root, track_id)
    }

    fn set_live_audio_fader(state: &mut AppState, track_id: TrackId) {
        state
            .dispatch_action(
                super::super::product_action::ProductAction::Audio(
                    super::super::product_action::AudioProductAction::EditChannelStrip(
                        mondrian_timeline::AudioChannelStripEditRequest {
                            owner: mondrian_timeline::AudioChannelStripOwner::Track { track_id },
                            edit: mondrian_timeline::AudioChannelStripEdit::SetFaderDb {
                                value: -6.0,
                            },
                        },
                    ),
                )
                .into_external_action(),
            )
            .expect("typed fader edit");
    }

    #[test]
    fn source_audio_uses_the_actual_shared_pcm_graph_and_keeps_program_cursor() {
        let (mut state, root, track_id) = live_audio_fixture(2);
        let program = state.active_sequence().unwrap();
        let asset = program.audio_tracks.iter().find(|track| track.id == track_id).unwrap().clips
            [0]
        .media_asset_id()
        .expect("real WAV Asset");
        let program_id = program.id;
        state.seek(3).expect("program seek");
        let program_frame = state.current_frame();
        let program_generation = state.project_author_generation();

        state.open_source_monitor(asset).expect("open audio source");
        let source_id = state.source_monitor_id().unwrap();
        assert_ne!(source_id, program_id);
        assert_eq!(state.current_frame(), program_frame);

        // The same production PCM renderer used for device playback must
        // compile the derived Source graph and decode the real WAV samples.
        let prepared = state
            .audio_playback_renderer("source PCM verification")
            .unwrap()
            .expect("source audio graph");
        assert_eq!(prepared.sequence_id, source_id);
        let rate = state.audio_sample_rate;
        let layout = state.audio_playback.output_layout().expect("audio output contract");
        let output = prepared
            .renderer
            .render(
                AudioPcmRenderRequest {
                    transport_activity: None,
                    start_sample: 0,
                    loop_position: None,
                    frame_count: 1024,
                    sample_rate: rate,
                    channel_layout: layout,
                    continuity: AudioPcmContinuity::Enter(AudioPcmRenderGeneration::new(1)),
                },
                &mondrian_core::ExecutionCancellationToken::new(),
            )
            .expect("real source PCM");
        let mondrian_media::AudioPcmRenderOutcome::Rendered(pcm) = output else {
            panic!("source WAV must produce PCM");
        };
        assert_eq!(pcm.frame_count(), 1024);
        assert!(pcm.samples.iter().any(|sample| sample.abs() > 0.01));
        drop(prepared);

        state.play().expect("play source audio");
        assert_eq!(
            state.current_audio_playback_author_binding().unwrap().unwrap().root_sequence_id,
            source_id
        );
        assert_eq!(
            state.audio_playback_author_binding.as_ref().unwrap().root_sequence_id,
            source_id
        );
        assert!(state.active_audio_delivery_evidence().is_some());
        assert!(state.is_playing());
        state.pause().expect("pause source audio");
        state.seek(program_frame).expect("return program");
        assert_eq!(state.source_monitor_id(), None);
        assert_eq!(state.current_frame(), program_frame);
        assert!(!state.is_playing());
        assert_eq!(state.project_author_generation(), program_generation);
        state.play().expect("program playback after source");
        assert_eq!(
            state.audio_playback_author_binding.as_ref().unwrap().root_sequence_id,
            program_id
        );
        state.pause().expect("pause program");
        assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        drop(state);
        root.close().unwrap();
    }

    #[test]
    fn committed_track_mute_replaces_running_pcm_without_restarting_transport() {
        let (mut state, root, track_id) = live_audio_fixture(1);
        state.play().expect("prepare running PCM");
        let before = state.playback_engine.snapshot();
        let generation = state.audio_playback_snapshot().generation;
        assert!(state.active_audio_delivery_evidence().is_some());
        let renderer = state
            .native_audio_renderer
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .expect("prepared source");
        let video_track_id = state.active_sequence().unwrap().video_tracks[0].id;
        state.set_track_visible(video_track_id, false).expect("visual-only edit");
        state
            .commit_active_sequence_edit("rename Sequence", |sequence| {
                sequence.name = "renamed audible Sequence".to_owned();
                Ok(())
            })
            .expect("author-only edit");
        assert_eq!(state.audio_playback_snapshot().generation, generation);
        assert!(Arc::ptr_eq(
            &renderer,
            &state
                .native_audio_renderer
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .expect("same prepared source"),
        ));
        assert!(
            renderer.native_author_snapshot_current(),
            "audible-equivalent edits must retain valid native author metadata without replacing DSP"
        );
        state.set_track_muted(track_id, true).expect("author mute");
        assert_eq!(state.playback_engine.snapshot(), before);
        assert!(
            state.audio_playback_snapshot().generation > generation,
            "committed mute must retire old PCM rather than leave the old source prepared"
        );
        assert!(
            state.active_audio_delivery_evidence().is_none(),
            "muted Program is proven silent"
        );
        let muted_generation = state.audio_playback_snapshot().generation;
        state.set_track_visible(video_track_id, true).expect("visual-only edit");
        assert_eq!(state.audio_playback_snapshot().generation, muted_generation);
        state.set_track_muted(track_id, false).expect("author unmute");
        assert_eq!(
            state.audio_playback_snapshot().generation,
            muted_generation + 1
        );
        assert!(state.active_audio_delivery_evidence().is_some());
        let audible_generation = state.audio_playback_snapshot().generation;
        set_live_audio_fader(&mut state, track_id);
        assert_eq!(
            state.audio_playback_snapshot().generation,
            audible_generation + 1,
            "one transaction must not rotate PCM twice through per-action refreshes"
        );
        // The test's old renderer alias also retains its native settlement scope.
        drop(renderer);
        assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        drop(state);
        root.close().unwrap();
    }

    #[test]
    fn nested_audio_commit_refreshes_pcm_when_root_revision_is_unchanged() {
        let (mut state, root, child_track) = live_audio_fixture(1);
        let child = state.active_sequence().unwrap().clone();
        let mut parent = Sequence::new("nested audio parent");
        parent
            .add_nested_audio_clip(
                parent.audio_tracks[0].id,
                mondrian_timeline::Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                    None,
                )
                .unwrap(),
                child.audio_program.outputs[0].id,
            )
            .unwrap();
        state.test_set_sequence(Some(parent));
        state.test_add_sequence(child.clone());
        state.play().expect("prepare nested PCM");
        let root_revision = state.active_sequence().unwrap().revision;
        let before = state.playback_engine.snapshot();
        let generation = state.audio_playback_snapshot().generation;
        state
            .commit_sequence_edit(child.id, "mute nested Track", |sequence| {
                sequence
                    .audio_tracks
                    .iter_mut()
                    .find(|track| track.id == child_track)
                    .unwrap()
                    .is_muted = true;
                Ok(())
            })
            .expect("commit child author edit");
        assert_eq!(state.active_sequence().unwrap().revision, root_revision);
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(state.audio_playback_snapshot().generation, generation + 1);
        // The root still executes its nested source; the child now renders silence.
        assert!(state.active_audio_delivery_evidence().is_some());
        assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        drop(state);
        root.close().unwrap();
    }

    #[test]
    fn committed_audio_edit_clears_old_pcm_when_new_source_cannot_prepare() {
        let (mut state, root, track_id) = live_audio_fixture(1);
        state.play().expect("prepare initial PCM");
        let generation = state.audio_playback_snapshot().generation;
        state.test_set_asset_library(Some(
            AssetLibrary::open(root.path().join("unbound-library")).unwrap(),
        ));
        set_live_audio_fader(&mut state, track_id);
        assert_eq!(
            mondrian_timeline::audio_channel_strip(
                state.active_sequence().unwrap(),
                mondrian_timeline::AudioChannelStripOwner::Track { track_id },
            )
            .unwrap()
            .fader_db,
            -6.0
        );
        assert!(state.audio_playback_snapshot().generation > generation);
        assert!(state.active_audio_delivery_evidence().is_none());
        assert!(state.latest_audio_meter_frame().is_none());
        assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        drop(state);
        root.close().unwrap();
    }

    #[test]
    #[ignore = "requires the actual default audio output; emits a quiet test tone"]
    fn physical_audio_explicit_missing_device_recovers_without_fallback() {
        use mondrian_media::{
            AudioPlaybackState, RealtimeAudioOutputDeviceId, RealtimeAudioOutputDeviceSelection,
            RealtimeAudioOutputLossReason,
        };
        type Selection = RealtimeAudioOutputDeviceSelection;
        fn poll_until(
            state: &mut AppState,
            condition: impl Fn(&AppState, &AudioPlaybackSnapshot) -> bool,
        ) -> AudioPlaybackSnapshot {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                state.advance_playback_clock_at(Instant::now());
                state.pump_audio_output().expect("physical audio poll");
                let audio = state.audio_playback_snapshot();
                if condition(state, &audio) {
                    return audio;
                }
                assert!(
                    Instant::now() < deadline,
                    "physical audio condition timed out: {audio:?}, clock={:?}, device={:?}",
                    state.playback_clock_master(),
                    state.latest_audio_output_device_evidence()
                );
                std::thread::sleep(Duration::from_millis(3));
            }
        }
        let (mut state, root, _) = live_audio_fixture(30);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let active = |state: &AppState, audio: &AudioPlaybackSnapshot| {
                state.playback_clock_master() == Some(ClockMaster::AudioDevice)
                    && state.requested_audio_playback_state() == Some(AudioPlaybackState::Active)
                    && audio.output.is_some_and(|output| {
                        output.active
                            && !output.stream_failed
                            && output.active_callback_consumed_frames
                                >= u64::from(output.contract.sample_rate) / 10
                    })
            };
            let original_author = state.project_author_generation();
            state.play().expect("play real audio");
            let initial = poll_until(&mut state, active);
            let initial_output = initial.output.unwrap();
            let device = state.latest_audio_output_device_evidence().expect("actual device");
            eprintln!(
                "initial device: {} at {} Hz",
                device.device_id.as_str(),
                initial_output.contract.sample_rate
            );
            let missing =
                RealtimeAudioOutputDeviceId::new("mondrian-test-absent:no-default-fallback")
                    .expect("valid opaque preference identity");
            assert_ne!(device.device_id, missing);
            let missing_selection = Selection::Specific { device_id: missing };
            assert!(state.set_audio_output_device_selection(missing_selection.clone()));
            let lost = poll_until(&mut state, |state, audio| {
                audio.output.is_none()
                    && state.requested_audio_playback_state()
                        == Some(AudioPlaybackState::DeviceUnavailable)
                    && state.playback_clock_master() == Some(ClockMaster::Synthetic)
                    && audio.output_lifecycle.last_lost_generation
                        == Some(initial_output.stream_generation)
            });
            assert_eq!(
                lost.output_lifecycle.last_loss.unwrap().reason,
                RealtimeAudioOutputLossReason::DeviceSelectionChanged
            );
            let hold = Instant::now() + Duration::from_millis(180);
            while Instant::now() < hold {
                state.advance_playback_clock_at(Instant::now());
                state.pump_audio_output().expect("unavailable device poll");
                assert!(state.audio_playback_snapshot().output.is_none());
                assert_eq!(state.audio_output_device_selection(), missing_selection);
                std::thread::sleep(Duration::from_millis(3));
            }
            let prior_frame = state.current_frame();
            let pinned = Selection::Specific { device_id: device.device_id.clone() };
            assert!(state.set_audio_output_device_selection(pinned.clone()));
            let recovered = poll_until(&mut state, active);
            let recovered_output = recovered.output.unwrap();
            let recovered_device = state.latest_audio_output_device_evidence().unwrap();
            assert_ne!(
                recovered_output.stream_generation,
                initial_output.stream_generation
            );
            assert_eq!(recovered_device.device_id, device.device_id);
            assert_eq!(recovered_device.selection, pinned);
            assert!(state.current_frame() >= prior_frame);
            assert_eq!(state.project_author_generation(), original_author);
            eprintln!(
                "reopened device: {} active frames={}, recovered stream={}",
                recovered_device.device_id.as_str(),
                recovered_output.active_callback_consumed_frames,
                recovered_output.stream_generation
            );
        }));
        let shutdown = state.shutdown_audio_playback_and_wait();
        drop(state);
        root.close().unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
        assert!(shutdown.all_workers_terminated(), "{shutdown:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a physical CoreAudio output device; emits a quiet test tone"]
    fn physical_coreaudio_live_authoring_retires_pcm_and_reacquires_clock() {
        fn wait_for_audio(state: &mut AppState, expected_peak: f32) -> serde_json::Value {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                state.advance_playback_clock_at(Instant::now());
                state.pump_audio_output().expect("physical Audio poll");
                let audio = state.audio_playback_snapshot();
                let peak = state.latest_audio_meter_frame().and_then(|frame| {
                    frame.targets.iter().find_map(|target| {
                        matches!(
                            target.target,
                            mondrian_audio::AudioMeterTarget::ProgramOutput(_)
                        )
                        .then(|| target.channels[0].sample_peak_linear)
                    })
                });
                if let Some(output) = audio.output.filter(|output| {
                    output.active
                        && !output.stream_failed
                        && output.active_callback_consumed_frames >= 4_800
                        && state.playback_clock_master() == Some(ClockMaster::AudioDevice)
                        && peak.is_some_and(|peak| (peak - expected_peak).abs() < 0.001)
                }) {
                    return serde_json::json!({
                        "pcm_generation": audio.generation,
                        "stream_generation": output.stream_generation,
                        "callback_count": output.callback_count,
                        "consumed_frames": output.active_callback_consumed_frames,
                        "underrun_frames": output.underrun_frames(),
                        "sample_rate": output.contract.sample_rate,
                        "channels": output.contract.channels(),
                        "program_peak": peak,
                        "clock_master": "AudioDevice",
                        "device": format!("{:?}", state.latest_audio_output_device_evidence()),
                        "snapshot": format!("{audio:?}"),
                    });
                }
                assert!(
                    Instant::now() < deadline,
                    "physical audio did not converge: {audio:?}, peak={peak:?}, clock={:?}",
                    state.playback_clock_master()
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let (mut state, root, track_id) = live_audio_fixture(30);
        let mut observations = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.play().expect("physical play");
            observations.push(wait_for_audio(&mut state, 0.05));
            let before = state.playback_engine.snapshot();
            state.set_track_muted(track_id, true).expect("live mute");
            assert_eq!(state.playback_engine.snapshot(), before);
            let until = Instant::now() + Duration::from_millis(150);
            while Instant::now() < until {
                state.advance_playback_clock_at(Instant::now());
                state.pump_audio_output().expect("muted poll");
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(state.active_audio_delivery_evidence().is_none());
            assert!(state.latest_audio_meter_frame().is_none());
            let muted = state.audio_playback_snapshot();
            assert!(muted
                .output
                .is_some_and(|output| !output.active && output.buffered_frames == 0));
            observations.push(serde_json::json!({"muted": true, "snapshot": format!("{muted:?}"), "clock": format!("{:?}", state.playback_clock_master())}));
            state.set_track_muted(track_id, false).expect("live unmute");
            observations.push(wait_for_audio(&mut state, 0.05));
            let before = state.playback_engine.snapshot();
            set_live_audio_fader(&mut state, track_id);
            assert_eq!(state.playback_engine.snapshot(), before);
            observations.push(wait_for_audio(&mut state, 0.05 * 10_f32.powf(-6.0 / 20.0)));
        }));
        let shutdown = state.shutdown_audio_playback_and_wait();
        let report = serde_json::json!({
            "classification": "DiagnosticOnly", "passed": result.is_ok() && shutdown.all_workers_terminated(),
            "observations": observations, "shutdown": shutdown,
            "limitation": "short physical Audio callback/PCM/clock test, no video or commercial endurance qualification",
        });
        println!("{}", serde_json::to_string(&report).unwrap());
        if let Some(path) = std::env::var_os("MONDRIAN_LIVE_AUDIO_EVIDENCE") {
            std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        }
        drop(state);
        root.close().unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
        assert!(shutdown.all_workers_terminated(), "{shutdown:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires two physical CoreAudio outputs and operator default-device changes; emits a quiet test tone"]
    fn physical_coreaudio_default_device_change_retires_stream_and_restores_clock() {
        fn wait_for_device(
            state: &mut AppState,
            previous_generation: Option<u64>,
            original_device: Option<&mondrian_media::RealtimeAudioOutputDeviceId>,
            returning: bool,
        ) -> (
            u64,
            mondrian_media::RealtimeAudioOutputDeviceId,
            serde_json::Value,
        ) {
            let timeout = if previous_generation.is_some() { 60 } else { 5 };
            let deadline = Instant::now() + Duration::from_secs(timeout);
            let mut previous_callback = None;
            let mut stable_since = None;
            let mut frozen_loss = None;
            loop {
                state.advance_playback_clock_at(Instant::now());
                state.pump_audio_output().expect("physical default-device poll");
                let audio = state.audio_playback_snapshot();
                if let Some(output) = audio.output {
                    if let Some((generation, count)) = previous_callback
                        && generation == output.stream_generation
                    {
                        assert!(output.callback_count >= count, "callback counter regressed");
                    }
                    previous_callback = Some((output.stream_generation, output.callback_count));
                    let device = state.latest_audio_output_device_evidence().unwrap();
                    let expected_device = original_device
                        .is_none_or(|original| (device.device_id == *original) == returning);
                    let recovered = output.active
                        && !output.stream_failed
                        && output.active_callback_consumed_frames >= 4_800
                        && previous_generation.is_none_or(|old| output.stream_generation > old)
                        && expected_device
                        && state.playback_clock_master() == Some(ClockMaster::AudioDevice);
                    if recovered {
                        let since = *stable_since.get_or_insert_with(Instant::now);
                        if previous_generation.is_some() {
                            let loss =
                                audio.output_lifecycle.last_loss.expect("retired stream receipt");
                            // CoreAudio may fail the old native stream before
                            // the owner's periodic default-identity poll. The
                            // production owner preserves that observed failure;
                            // the new physical device ID proves this transition.
                            match loss.reason {
                                mondrian_media::RealtimeAudioOutputLossReason::DefaultDeviceChanged => {}
                                mondrian_media::RealtimeAudioOutputLossReason::BackendFailure => {
                                    assert!(loss.final_output.stream_failed, "backend loss lacks a native failure");
                                }
                                reason => panic!("unexpected default-device retirement: {reason:?}"),
                            }
                            assert_eq!(
                                Some(loss.final_output.stream_generation),
                                previous_generation
                            );
                            assert!(!loss.final_output.active);
                            if let Some(frozen) = frozen_loss {
                                assert_eq!(loss, frozen, "retired callback evidence changed");
                            }
                            frozen_loss = Some(loss);
                        }
                        if since.elapsed() >= Duration::from_secs(1) {
                            assert_eq!(audio.active_interval_underrun_frames, 0);
                            return (
                                output.stream_generation,
                                device.device_id.clone(),
                                serde_json::json!({
                                    "device_id": device.device_id,
                                    "device_name": device.device_name,
                                    "host": device.host_name,
                                    "sample_rate": output.contract.sample_rate,
                                    "channels": output.contract.channels(),
                                    "stream_generation": output.stream_generation,
                                    "callback_count": output.callback_count,
                                    "consumed_frames": output.active_callback_consumed_frames,
                                    "default_device_change_count": audio.output_lifecycle.default_device_change_count,
                                    "clock_master": "AudioDevice",
                                    "snapshot": format!("{audio:?}"),
                                }),
                            );
                        }
                    } else {
                        stable_since = None;
                        frozen_loss = None;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "default-device recovery timed out: {audio:?}"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let (mut state, root, _) = live_audio_fixture(150);
        let mut observations = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.play().expect("physical play");
            let (first_generation, original, evidence) =
                wait_for_device(&mut state, None, None, false);
            observations.push(evidence);
            println!("COREAUDIO_DEFAULT_CHANGE_READY: select a different system default output");
            let (second_generation, changed, evidence) =
                wait_for_device(&mut state, Some(first_generation), Some(&original), false);
            assert_ne!(changed, original);
            observations.push(evidence);
            println!("COREAUDIO_DEFAULT_RETURN_READY: restore the original system default output");
            let (_, restored, evidence) =
                wait_for_device(&mut state, Some(second_generation), Some(&original), true);
            assert_eq!(restored, original);
            observations.push(evidence);
            let lifecycle = state.audio_playback_snapshot().output_lifecycle;
            assert_eq!(lifecycle.lost_count, 2);
            assert_eq!(
                lifecycle.default_device_change_count + lifecycle.backend_loss_count,
                2
            );
            assert_eq!(lifecycle.controlled_recycle_count, 0);
            assert_eq!(lifecycle.device_selection_change_count, 0);
            assert_eq!(lifecycle.deactivation_failed_count, 0);
        }));
        let final_audio_snapshot = state.audio_playback_snapshot();
        let shutdown = state.shutdown_audio_playback_and_wait();
        let report = serde_json::json!({
            "classification": if result.is_ok() && shutdown.all_workers_terminated() { "Passed" } else { "Failed" },
            "observations": observations,
            "final_audio_snapshot": format!("{final_audio_snapshot:?}"),
            "shutdown": shutdown,
            "limitation": "physical default-output round trip; no video or endurance qualification",
        });
        println!("{}", serde_json::to_string(&report).unwrap());
        if let Some(path) = std::env::var_os("MONDRIAN_LIVE_AUDIO_EVIDENCE") {
            std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        }
        drop(state);
        root.close().unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
        assert!(shutdown.all_workers_terminated(), "{shutdown:?}");
    }

    #[test]
    fn endurance_shutdown_consumes_the_app_states_actual_audio_owner() {
        let mut state = AppState::new();
        let initial = state.shutdown_audio_playback_and_wait();
        assert!(initial.all_workers_terminated());
        state.audio_playback = AppAudioPlayback::Available(Box::new(
            AudioPlayback::new(mondrian_media::AudioPlaybackConfig::product_default())
                .expect("start deterministic Audio Playback owner"),
        ));

        let evidence = state.shutdown_audio_playback_and_wait();

        assert_eq!(evidence.render_workers_started, 1);
        assert_eq!(evidence.render_workers_terminated, 1);
        assert!(evidence.all_workers_terminated());
        assert_eq!(
            state.audio_playback_unavailable_reason(),
            Some("Audio Playback was synchronously retired")
        );
        let repeated = state.shutdown_audio_playback_and_wait();
        assert_eq!(repeated.schema_version, 3);
        assert_eq!(repeated.render_workers_started, 0);
        assert!(repeated.shutdown_resource_facts_complete_at_deadline);
        assert!(!repeated.shutdown_owner_lifetime_unresolved_at_deadline);
        assert!(repeated.all_workers_terminated());
    }

    #[test]
    fn unavailable_audio_shutdown_returns_complete_resolved_current_schema_receipts() {
        let sample_rate = 48_000;
        let mut playback = AppAudioPlayback::Unavailable {
            sample_rate,
            reason: "injected unavailable Audio owner".to_owned(),
        };

        let synchronous = playback.shutdown_and_wait(sample_rate);
        assert_eq!(synchronous.schema_version, 3);
        assert!(synchronous.shutdown_resource_facts_complete_at_deadline);
        assert!(!synchronous.shutdown_owner_lifetime_unresolved_at_deadline);
        assert!(synchronous.all_workers_terminated());

        let deadline = playback.shutdown_until(sample_rate, Instant::now());
        assert_eq!(deadline.schema_version, 3);
        assert!(deadline.shutdown_resource_facts_complete_at_deadline);
        assert!(!deadline.shutdown_owner_lifetime_unresolved_at_deadline);
        assert!(deadline.all_workers_terminated());
    }

    #[test]
    fn direct_and_dispatched_play_fail_without_sequence_and_preserve_transport() {
        let mut state = AppState::new();
        let engine_before = state.playback_engine.snapshot();
        let audio_before = state.audio_playback.snapshot(AudioPlaybackMode::Idle);

        assert!(state.play().is_err());
        assert_eq!(state.playback_engine.snapshot(), engine_before);
        assert_eq!(
            state.audio_playback.snapshot(AudioPlaybackMode::Idle),
            audio_before
        );

        assert!(state.dispatch_action(mondrian_editor_state::Action::Play).is_err());
        assert_eq!(state.playback_engine.snapshot(), engine_before);
        assert_eq!(
            state.audio_playback.snapshot(AudioPlaybackMode::Idle),
            audio_before
        );
    }

    #[test]
    fn app_shuttle_uses_signed_engine_rate_and_explicitly_mutes_non_1x_audio() {
        let mut state = state_with_sequence(20);
        state.seek(10).expect("position");
        state.shuttle(PlaybackShuttleDirection::Reverse).expect("reverse");
        assert_eq!(
            state.playback_engine.snapshot().rate,
            PlaybackRate::REVERSE_1X
        );
        assert_eq!(
            state
                .preview_execution_snapshot(state.playback_observation_instant_anchor)
                .transport()
                .playback_direction(),
            mondrian_media::PreviewPlaybackDirection::Reverse
        );
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Idle);
        assert!(!state.observe_viewer_frame_delivery(FrameDeliveryKind::Ready));
        let demand = state
            .playback_engine
            .frame_demand()
            .map(|demand| demand.identity())
            .expect("reverse demand");
        assert!(state.observe_video_preroll_at_wall(
            demand,
            0,
            0,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            state.playback_observation_instant_anchor,
        ));

        let reverse = state.advance_playback_clock(Duration::from_millis(40));
        assert_eq!(reverse.status, PlaybackAdvanceStatus::Advanced);
        assert_eq!(reverse.frames_advanced, -1);
        assert_eq!(reverse.current_frame, 9);

        state.shuttle(PlaybackShuttleDirection::Reverse).expect("faster reverse");
        assert_eq!(
            state.playback_engine.snapshot().rate,
            PlaybackRate::new(-2, 1).expect("rate")
        );
        state.pause().expect("K pause");
        state.shuttle(PlaybackShuttleDirection::Forward).expect("forward");
        assert_eq!(
            state.playback_engine.snapshot().rate,
            PlaybackRate::FORWARD_1X
        );
        assert_eq!(
            state
                .preview_execution_snapshot(state.playback_observation_instant_anchor)
                .transport()
                .playback_direction(),
            mondrian_media::PreviewPlaybackDirection::Forward
        );
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Preroll);
    }

    #[test]
    fn video_only_transport_does_not_report_an_absent_audio_device() {
        let mut state = state_with_sequence(20);
        state.play().expect("silent transport");
        state.pump_audio_output().expect("poll silent transport");
        assert!(state.native_audio_renderer.is_none());
        assert_eq!(state.requested_audio_playback_state(), None);
        state.stop().expect("stop");
    }

    #[test]
    fn unavailable_audio_execution_is_explicit_and_keeps_transport_synthetic() {
        let mut state = state_with_sequence(20);
        state.audio_playback = AppAudioPlayback::Unavailable {
            sample_rate: state.audio_sample_rate,
            reason: "injected render-worker spawn failure".to_owned(),
        };

        assert_eq!(state.requested_audio_playback_state(), None);
        state.play().expect("video transport can use Synthetic master");
        state
            .pump_audio_output()
            .expect("explicit unavailable audio has no false device transition");

        assert_eq!(
            state.audio_playback_snapshot().state,
            mondrian_media::AudioPlaybackState::ExecutionUnavailable
        );
        assert_eq!(
            state.audio_playback_unavailable_reason(),
            Some("injected render-worker spawn failure")
        );
        assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
        assert_eq!(
            state.requested_audio_playback_state(),
            Some(mondrian_media::AudioPlaybackState::ExecutionUnavailable)
        );
        state.pause().expect("pause transport");
        assert_eq!(state.requested_audio_playback_state(), None);
    }

    #[test]
    fn unresolved_audio_dependency_cannot_commit_play_transport() {
        let mut state = state_with_sequence(20);
        let sequence = state.active_sequence().expect("sequence").clone();
        let mut sequence = sequence;
        let tb = sequence.time_base();
        sequence.audio_tracks[0]
            .add_clip(Clip::new(AssetId::new(), tt(0, tb), tt(10, tb)).expect("audio placement"))
            .expect("add audio placement");
        state.test_set_sequence(Some(sequence));
        let engine_before = state.playback_engine.snapshot();
        let audio_before = state.audio_playback.snapshot(AudioPlaybackMode::Idle);

        let error = state.play().expect_err("unresolved audio dependency must fail closed");
        let mondrian_core::MondrianError::ActionNotExecuted { action, reason } = error else {
            panic!("play preparation must return a typed action failure");
        };
        assert_eq!(action, "play");
        assert!(reason.contains("Asset "));
        assert!(reason.contains(" is unavailable"));
        assert_eq!(state.playback_engine.snapshot(), engine_before);
        assert_eq!(
            state.audio_playback.snapshot(AudioPlaybackMode::Idle),
            audio_before
        );
    }

    #[test]
    fn play_binds_timeline_and_starts_one_epoch() {
        let mut state = state_with_sequence(20);
        let before = state.playback_engine.snapshot().epoch;
        state.test_advance_project_generation();
        let sequence_revision = state.active_sequence().expect("sequence").revision.get();

        state.play().expect("play");

        let after = state.playback_engine.snapshot();
        assert_eq!(after.epoch.get(), before.get() + 1);
        assert_eq!(after.state, TransportState::Priming);
        assert_eq!(state.playback_engine.timeline_revision(), sequence_revision);
        assert_ne!(state.playback_engine.timeline_revision(), 91);
        assert!(state.pending_playback_frame_demand_identity().is_some());
    }

    #[test]
    fn play_with_loop_projects_the_current_frame_and_plain_play_clears_loop() {
        let mut state = state_with_sequence(40);
        let grid = state.playback_time_base();
        let range = TimelineTimeRange::new(tt(2, grid), tt(3, grid)).unwrap();
        state.play_with_loop(range).unwrap();
        let admitted = state.playback_engine.snapshot();
        let sample_loop = state.playback_engine.sample_loop().unwrap();
        let duration = |sample: AudioSamplePosition| {
            let elapsed_ns = u128::try_from(sample.sample()).unwrap() * 1_000_000_000
                / u128::from(sample.rate().hz());
            Duration::from_nanos(u64::try_from(elapsed_ns).unwrap())
        };
        let observed_at = state.playback_observation_instant_anchor;
        current_playback_ready_at(&mut state, observed_at);
        state.advance_playback_clock(duration(sample_loop.end()));
        let wrapped = state.playback_engine.snapshot();
        assert_eq!(wrapped.position, FramePosition::new(2, grid));
        assert_eq!(wrapped.epoch, admitted.epoch);
        state.play().unwrap();
        assert_eq!(state.playback_engine.sample_loop(), None);
    }

    fn audio_snapshot() -> RealtimeAudioOutputSnapshot {
        RealtimeAudioOutputSnapshot {
            captured_at: Instant::now(),
            stream_generation: 3,
            contract: mondrian_media::RealtimeAudioOutputContract {
                sample_rate: 48_000,
                channel_layout: AudioChannelLayout::Stereo,
                sample_format: mondrian_media::RealtimeAudioSampleFormat::F32,
                channel_semantics: mondrian_media::RealtimeAudioChannelSemantics::StereoConvention,
                supported_buffer_size: mondrian_media::RealtimeAudioSupportedBufferSize::Unknown,
                candidates: mondrian_media::RealtimeAudioCandidateCounts {
                    enumerated: 1,
                    matching_channels: 1,
                    matching_sample_rate: 1,
                    executable: 1,
                },
            },
            callback_consumed_frames: 960,
            active_callback_consumed_frames: 480,
            inactive_callback_frames: 0,
            active_duration: Some(Duration::from_millis(10)),
            callback_count: 2,
            stream_sample_rate: 48_000,
            stream_underrun_frames: 0,
            last_callback_frames: 480,
            last_callback_playback_delay: Some(Duration::from_millis(10)),
            last_callback_playback_delay_uncertainty: Some(Duration::from_millis(10)),
            last_callback_clock_offset_ns: None,
            last_callback_age: Some(Duration::from_millis(1)),
            buffered_frames: 5_760,
            stream_failed: false,
            active: true,
        }
    }

    fn audio_anchor(sample: i64) -> AudioSamplePosition {
        AudioSamplePosition::new(
            sample,
            AudioSampleRate::new(48_000).expect("test sample rate"),
        )
    }

    #[test]
    fn audio_adapter_distinguishes_transient_uncertainty_from_device_loss() {
        let state = state_with_sequence(20);
        let epoch = state.playback_engine.snapshot().epoch;

        let ready = audio_device_clock_observation(
            audio_snapshot(),
            epoch,
            MonotonicTimestamp::ZERO,
            false,
            audio_anchor(0),
            true,
            false,
        )
        .expect("valid audio observation");
        assert_eq!(ready.state, AudioDeviceClockState::Running);
        assert_eq!(
            ready.grade,
            AudioClockObservationGrade::CallbackConsumptionEstimate
        );
        assert_eq!(ready.estimated_latency_frames, 432);
        assert_eq!(ready.uncertainty_frames, 480);

        let mut stale = audio_snapshot();
        stale.last_callback_age = Some(Duration::from_millis(101));
        assert_eq!(
            audio_device_clock_observation(
                stale,
                epoch,
                MonotonicTimestamp::ZERO,
                false,
                audio_anchor(0),
                true,
                false,
            )
            .expect("valid stale observation")
            .state,
            AudioDeviceClockState::Uncertain
        );

        let mut unprimed = audio_snapshot();
        unprimed.buffered_frames = 5_759;
        assert_eq!(
            audio_device_clock_observation(
                unprimed,
                epoch,
                MonotonicTimestamp::ZERO,
                false,
                audio_anchor(0),
                false,
                false,
            )
            .expect("valid unprimed observation")
            .state,
            AudioDeviceClockState::Uncertain
        );

        let mut implausibly_fast = audio_snapshot();
        implausibly_fast.active_callback_consumed_frames = 480_000;
        implausibly_fast.active_duration = Some(Duration::from_millis(100));
        assert_eq!(
            audio_device_clock_observation(
                implausibly_fast,
                epoch,
                MonotonicTimestamp::ZERO,
                false,
                audio_anchor(0),
                true,
                false,
            )
            .expect("valid implausible observation")
            .state,
            AudioDeviceClockState::Uncertain
        );

        let mut failed = audio_snapshot();
        failed.stream_failed = true;
        assert_eq!(
            audio_device_clock_observation(
                failed,
                epoch,
                MonotonicTimestamp::ZERO,
                true,
                audio_anchor(0),
                true,
                false,
            )
            .expect("valid failed-stream observation")
            .state,
            AudioDeviceClockState::Unavailable
        );
        assert_eq!(
            audio_device_clock_observation(
                failed,
                epoch,
                MonotonicTimestamp::ZERO,
                true,
                audio_anchor(0),
                true,
                true,
            )
            .expect("post-drop frozen callback evidence remains measurable")
            .state,
            AudioDeviceClockState::Running
        );
    }

    #[test]
    fn audio_adapter_waits_until_consumption_covers_reported_latency() {
        let mut state = state_with_sequence(20);
        play_ready(&mut state);
        let mut snapshot = audio_snapshot();
        snapshot.callback_consumed_frames = 14_950;
        snapshot.active_callback_consumed_frames = 512;
        snapshot.active_duration = Some(Duration::from_micros(1_078));
        snapshot.callback_count = 28;
        snapshot.last_callback_frames = 512;
        snapshot.last_callback_playback_delay = Some(Duration::from_micros(12_792));
        snapshot.last_callback_age = Some(Duration::from_micros(521));

        let observation = audio_device_clock_observation(
            snapshot,
            state.playback_engine.snapshot().epoch,
            state.playback_engine.monotonic_high_water(),
            false,
            audio_anchor(38_796),
            true,
            false,
        )
        .expect("internally consistent early callback observation");

        assert_eq!(observation.estimated_latency_frames, 590);
        assert_eq!(observation.state, AudioDeviceClockState::Uncertain);
        state
            .playback_engine
            .observe_audio_device_clock(observation)
            .expect("early device position remains non-authoritative");
        assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
    }

    #[test]
    fn native_playback_delay_uses_its_measured_uncertainty() {
        let state = state_with_sequence(20);
        let epoch = state.playback_engine.snapshot().epoch;
        let mut native = audio_snapshot();
        native.last_callback_playback_delay_uncertainty = Some(Duration::from_micros(50));
        native.last_callback_age = Some(Duration::from_millis(5));

        let observation = audio_device_clock_observation(
            native,
            epoch,
            MonotonicTimestamp::ZERO,
            true,
            audio_anchor(0),
            true,
            false,
        )
        .expect("native clock observation");

        assert_eq!(observation.uncertainty_frames, 3);
    }

    #[test]
    fn timestamped_playback_delay_retains_age_beyond_submitted_tail() {
        let state = state_with_sequence(20);
        let epoch = state.playback_engine.snapshot().epoch;
        let mut timestamped = audio_snapshot();
        timestamped.last_callback_age = Some(Duration::from_millis(25));
        let timestamped_observation = audio_device_clock_observation(
            timestamped,
            epoch,
            MonotonicTimestamp::ZERO,
            true,
            audio_anchor(0),
            true,
            false,
        )
        .expect("timestamped observation");
        assert_eq!(timestamped_observation.uncertainty_frames, 720);

        let mut fallback = timestamped;
        fallback.last_callback_playback_delay = None;
        let fallback_observation = audio_device_clock_observation(
            fallback,
            epoch,
            MonotonicTimestamp::ZERO,
            true,
            audio_anchor(0),
            true,
            false,
        )
        .expect("untimestamped observation");
        assert_eq!(fallback_observation.uncertainty_frames, 1_200);
    }
    #[test]
    fn long_lived_audio_master_uses_incremental_clock_validation_after_handoff() {
        let mut state = state_with_sequence(20_000);
        play_ready(&mut state);
        let epoch = state.playback_engine.snapshot().epoch;
        let initial_observed_at = state.playback_engine.monotonic_high_water();
        let initial = audio_device_clock_observation(
            audio_snapshot(),
            epoch,
            initial_observed_at,
            false,
            audio_anchor(0),
            true,
            false,
        )
        .expect("initial observation");
        state
            .playback_engine
            .observe_audio_device_clock(initial)
            .expect("initial AudioDevice handoff");
        assert_eq!(
            state.playback_clock_master(),
            Some(ClockMaster::AudioDevice)
        );

        // About 156 ppm of cumulative lead exceeds the old activation-wide
        // one-buffer allowance after two minutes. The adjacent observation is
        // still inside its explicit 10 ms uncertainty and remains a valid
        // device-clock progression.
        let mut long_lived = audio_snapshot();
        long_lived.callback_consumed_frames = 5_761_380;
        long_lived.active_callback_consumed_frames = 5_760_900;
        long_lived.active_duration = Some(Duration::from_secs(120));
        long_lived.callback_count = 12_000;
        let observed_at = initial_observed_at
            .checked_add(Duration::from_secs(120))
            .expect("two-minute observation time");
        let observation = audio_device_clock_observation(
            long_lived,
            epoch,
            observed_at,
            true,
            audio_anchor(0),
            true,
            false,
        )
        .expect("long-lived observation");
        assert_eq!(observation.state, AudioDeviceClockState::Running);
        state
            .playback_engine
            .observe_audio_device_clock(observation)
            .expect("incremental device-clock validation");
        assert_eq!(
            state.playback_clock_master(),
            Some(ClockMaster::AudioDevice),
            "snapshot={:?}",
            state.playback_engine.snapshot()
        );
    }

    #[test]
    fn underrun_recovery_consumes_final_device_position_before_synthetic_handoff() {
        let mut state = state_with_sequence(20);
        play_ready(&mut state);
        let epoch = state.playback_engine.snapshot().epoch;
        let initial = audio_device_clock_observation(
            audio_snapshot(),
            epoch,
            state.playback_engine.monotonic_high_water(),
            false,
            audio_anchor(0),
            true,
            false,
        )
        .expect("valid initial audio observation");
        state.playback_engine.observe_audio_device_clock(initial).expect("audio master");
        state.advance_playback_clock(Duration::from_millis(30));
        assert_eq!(state.current_frame(), 0);

        let mut final_output = audio_snapshot();
        let handled_at = state.playback_observation_instant_anchor + Duration::from_millis(1);
        final_output.captured_at = handled_at;
        final_output.callback_consumed_frames = 2_880;
        final_output.active_callback_consumed_frames = 2_400;
        final_output.active_duration = Some(Duration::from_millis(50));
        final_output.callback_count = 6;
        final_output.stream_underrun_frames = 960;
        state
            .observe_final_audio_clock_before_recovery(final_output, audio_anchor(0), handled_at)
            .expect("final audio observation and Synthetic handoff");
        assert_eq!(state.current_frame(), 1);
        assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
        state.advance_playback_clock(Duration::from_millis(40));
        assert_eq!(state.current_frame(), 2);
        assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
    }

    #[test]
    fn invalid_final_device_evidence_cannot_block_confirmed_loss_handoff() {
        let mut state = state_with_sequence(20);
        play_ready(&mut state);
        // Startup need not complete before an absolute ten-millisecond timestamp.
        // Exercise a nonzero Engine clock independently of physical scheduling.
        let initialized_at = state
            .playback_engine
            .monotonic_high_water()
            .checked_add(Duration::from_millis(20))
            .expect("initialization timestamp");
        state
            .playback_engine
            .tick(initialized_at)
            .expect("nonzero initialized Engine clock");
        let observation = audio_device_clock_observation(
            audio_snapshot(),
            state.playback_engine.snapshot().epoch,
            state.playback_engine.monotonic_high_water(),
            false,
            audio_anchor(0),
            true,
            false,
        )
        .expect("valid audio observation");
        state
            .playback_engine
            .observe_audio_device_clock(observation)
            .expect("qualify audio master");
        let advanced_at = state
            .playback_engine
            .monotonic_high_water()
            .checked_add(Duration::from_millis(10))
            .expect("advanced timestamp");
        state
            .playback_engine
            .tick(advanced_at)
            .expect("advance Engine timestamp beyond App adapter timestamp");
        let handled_at = state.playback_observation_instant_anchor;
        let final_output =
            RealtimeAudioOutputSnapshot { captured_at: handled_at, ..audio_snapshot() };
        assert!(
            state
                .playback_timestamp_for_observation(final_output.captured_at)
                .expect("projection")
                < state.playback_engine.monotonic_high_water(),
            "the frozen final evidence must be older than the authoritative Engine clock"
        );
        let result = state.handle_audio_playback_event(
            AudioPlaybackEvent::DeviceLost {
                reason: mondrian_media::RealtimeAudioOutputLossReason::BackendFailure,
                final_output,
                final_media_anchor: Some(audio_anchor(0)),
            },
            handled_at,
        );

        assert!(result.is_ok());
        assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
    }

    #[test]
    fn render_worker_exit_becomes_explicitly_unavailable_and_synthetic_mastered() {
        let mut state = state_with_sequence(20);
        play_ready(&mut state);
        let observation = audio_device_clock_observation(
            audio_snapshot(),
            state.playback_engine.snapshot().epoch,
            state.playback_engine.monotonic_high_water(),
            false,
            audio_anchor(0),
            true,
            false,
        )
        .expect("valid audio observation");
        state
            .playback_engine
            .observe_audio_device_clock(observation)
            .expect("qualify audio master");

        let result = state.handle_audio_playback_event(
            AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly {
                reason: "injected early exit".to_owned(),
            },
            Instant::now(),
        );

        assert!(result.is_err());
        assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
        assert_eq!(
            state.audio_playback_snapshot().state,
            mondrian_media::AudioPlaybackState::ExecutionUnavailable
        );
        assert_eq!(
            state.audio_playback_unavailable_reason(),
            Some("audio render worker stopped unexpectedly: injected early exit")
        );
    }

    #[test]
    fn endurance_audio_failure_ledger_survives_terminal_owner_replacement() {
        let mut retired = AudioPlaybackSnapshot::execution_unavailable();
        retired.render_substitution_count = 2;
        retired.render_generation_recovery_count = 3;
        retired.underrun_recovery_count = 5;
        retired.output_lifecycle.backend_loss_count = 7;
        retired.output_lifecycle.deactivation_failed_count = 11;
        let mut ledger = AudioEnduranceFailureLedger::default();
        ledger.absorb(retired);

        let mut replacement = AudioPlaybackSnapshot::execution_unavailable();
        replacement.render_substitution_count = 13;
        replacement.render_generation_recovery_count = 17;
        replacement.underrun_recovery_count = 19;
        replacement.output_lifecycle.backend_loss_count = 23;
        replacement.output_lifecycle.deactivation_failed_count = 29;
        let projected = ledger.project(replacement);

        assert_eq!(projected.render_substitution_count, 15);
        assert_eq!(projected.render_generation_recovery_count, 20);
        assert_eq!(projected.underrun_recovery_count, 24);
        assert_eq!(projected.output_lifecycle.backend_loss_count, 30);
        assert_eq!(projected.output_lifecycle.deactivation_failed_count, 40);
    }

    #[test]
    fn production_adapter_reports_warm_seek_and_delivery_latency() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        state.seek_with_source(10, TimelineSeekSource::PointerDrag).expect("seek");
        let completed_at = state.playback_observation_instant_anchor + Duration::from_millis(120);
        state.advance_playback_clock_at(completed_at);
        assert_eq!(state.playback_observation_instant_anchor, completed_at);
        assert_eq!(
            state.playback_observation_time_anchor,
            state.playback_engine.monotonic_high_water()
        );
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("warm seek presentation ticket");
        assert_eq!(
            state
                .complete_frame_presentation(ticket, completed_at)
                .map(FramePresentationCompletion::delivery)
                .map(FrameDelivery::kind),
            Some(FrameDeliveryKind::Ready)
        );
        let demand = state.playback_engine.frame_demand().expect("warm seek demand").identity();
        assert!(state.observe_video_preroll_at_wall(
            demand,
            0,
            0,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            completed_at
        ));

        let report = state.playback_evidence_report();

        assert!(report.snapshot_count >= 4);
        assert!(report.demand_count >= 2);
        assert_eq!(report.deliveries.ready, 2);
        assert_eq!(report.warm_seek_latency.count, 1);
        assert_eq!(report.warm_seek_latency.p95_us, 120_000);
        assert!(report.clock_residency.synthetic_us >= 40_000);
        assert_eq!(
            report.schema_version,
            mondrian_playback::PLAYBACK_EVIDENCE_SCHEMA_VERSION
        );
    }

    #[test]
    fn paused_seek_presentation_records_real_warm_latency() {
        let mut state = state_with_sequence(40);

        state.seek_with_source(10, TimelineSeekSource::PointerDrag).expect("seek");
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("paused seek presentation ticket");
        let completed_at = state.playback_observation_instant_anchor + Duration::from_millis(120);
        assert_eq!(
            state
                .complete_frame_presentation(ticket, completed_at)
                .map(FramePresentationCompletion::delivery)
                .map(FrameDelivery::kind),
            Some(FrameDeliveryKind::Ready)
        );

        let report = state.playback_evidence_report();
        assert_eq!(report.deliveries.ready, 1);
        assert_eq!(report.warm_seek_latency.count, 1);
        assert_eq!(report.warm_seek_latency.p95_us, 120_000);

        state.play().expect("play");
        assert_eq!(
            state.playback_engine.monotonic_high_water(),
            state.playback_evidence_now
        );
    }

    #[test]
    fn advance_playback_clock_accumulates_subframe_ticks() {
        let mut state = state_with_sequence(20);
        play_ready(&mut state);

        let waiting = state.advance_playback_clock(Duration::from_millis(10));
        assert_eq!(waiting.status, PlaybackAdvanceStatus::WaitingForFrame);
        assert_eq!(state.current_frame(), 0);

        for _ in 0..3 {
            state.advance_playback_clock(Duration::from_millis(10));
        }

        assert_eq!(state.current_frame(), 1);
        assert!(state.is_playing());
    }

    #[test]
    fn late_viewer_delivery_does_not_hold_synthetic_clock() {
        let mut state = state_with_sequence(20);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        observe_current_frame_delivery_at_projection(&mut state, FrameDeliveryKind::Late);

        let advanced = state.advance_playback_clock(Duration::from_millis(40));

        assert_eq!(advanced.status, PlaybackAdvanceStatus::Advanced);
        assert_eq!(advanced.current_frame, 2);
        assert!(state.is_playing());
    }

    #[test]
    fn priming_grants_audio_preroll_before_consumption() {
        let mut state = state_with_sequence(20);
        state.play().expect("play");

        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Priming
        );
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Preroll);

        state.advance_playback_clock(Duration::from_millis(1499));
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Priming
        );
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Preroll);

        state.advance_playback_clock(Duration::from_millis(2));
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Playing
        );
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Consume);

        state.pause().expect("pause");
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Idle);
    }

    #[test]
    fn sustained_late_deliveries_expose_lower_runtime_preview_scale_to_adapters() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);

        for _ in 0..12 {
            state.advance_playback_clock(Duration::from_millis(40));
            observe_current_frame_delivery_at_projection(&mut state, FrameDeliveryKind::Late);
        }

        // The sustained-late window degrades one step per full pressure
        // window. macOS's monotonic clock lands an extra pressure sample in
        // the same deterministic tick sequence, so the engine reaches a
        // second degradation step there. The behavior contract is the same:
        // sustained late delivery must drop the runtime preview scale below
        // Full and enter Recovering.
        let degraded_scale = state.playback_preview_resolution_scale();
        assert_ne!(
            degraded_scale,
            PreviewResolutionScale::Full,
            "sustained late deliveries must degrade the runtime preview scale"
        );
        assert!(
            degraded_scale.dimension_divisor() >= PreviewResolutionScale::Half.dimension_divisor(),
            "sustained late deliveries must degrade to at least Half scale"
        );
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Recovering
        );
        assert_eq!(state.audio_playback_mode(), AudioPlaybackMode::Consume);

        state.pause().expect("pause");
        assert_eq!(
            state.playback_preview_resolution_scale(),
            PreviewResolutionScale::Full,
            "paused still-frame work must return to the authored preview scale"
        );
    }

    #[test]
    fn presentation_completion_crossing_deadline_is_late_in_policy_and_evidence() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("playing presentation ticket");
        let completed_at = state.playback_observation_instant_anchor + Duration::from_millis(41);

        let completion = state
            .complete_frame_presentation(ticket, completed_at)
            .expect("accepted late presentation");
        assert_eq!(completion.delivery().kind(), FrameDeliveryKind::Late);

        let report = state.playback_evidence_report();
        assert_eq!(report.deliveries.ready, 1);
        assert_eq!(report.deliveries.late, 1);
        assert_eq!(report.demand_latency.count, 2);
        assert!(report.demand_latency.p95_us >= 41_000);
    }

    #[test]
    fn prepared_publication_crossing_deadline_cannot_become_current() {
        let mut state = state_with_sequence(40);
        state.set_playback_frame_running(4);
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("playing presentation ticket");
        let evidence_before = state.playback_evidence_report();
        let published = std::cell::Cell::new(false);
        let publication = FramePresentationPublication::prepared(|| published.set(true));
        state.playback_observation_instant_anchor = Instant::now() - Duration::from_secs(10);

        let disposition = state.finalize_frame_presentation(Some(ticket), publication);

        assert!(
            matches!(
                disposition,
                FramePresentationDisposition::DroppedLate(completion)
                    if completion.delivery().kind() == FrameDeliveryKind::Late
            ),
            "the publication commit instant, not its earlier preparation instant, decides timeliness"
        );
        assert!(
            !published.get(),
            "a prepared output that missed the commit deadline must never become current"
        );
        let evidence_after = state.playback_evidence_report();
        assert_eq!(
            evidence_after.deliveries.ready, evidence_before.deliveries.ready,
            "crossing the publication deadline cannot create false Ready evidence"
        );
        assert_eq!(
            evidence_after.deliveries.late,
            evidence_before.deliveries.late + 1
        );
    }

    #[test]
    fn already_visible_publication_observed_after_deadline_remains_presentable() {
        let mut state = state_with_sequence(40);
        state.set_playback_frame_running(4);
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("playing presentation ticket");
        state.playback_observation_instant_anchor = Instant::now() - Duration::from_secs(10);
        let observed_at = Instant::now();
        let published = std::cell::Cell::new(false);

        let disposition = state.finalize_already_visible_frame_presentation(
            Some(ticket),
            observed_at,
            FramePresentationPublication::prepared(|| published.set(true)),
        );

        assert!(matches!(
            disposition,
            FramePresentationDisposition::Presented(completion)
                if completion.delivery().kind() == FrameDeliveryKind::Degraded
                    && completion.delivery().completed_at()
                        == state.playback_engine.monotonic_high_water()
        ));
        assert!(published.get());
        assert_eq!(state.playback_evidence_report().deliveries.late, 0);
        assert_eq!(state.playback_evidence_report().deliveries.degraded, 1);
    }

    #[test]
    fn stale_already_visible_alias_cannot_consume_replacement_demand() {
        let mut state = state_with_sequence(40);
        state.set_playback_frame_running(4);
        let stale = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("original presentation ticket");
        state.set_playback_frame_running(5);
        let replacement =
            state.pending_playback_frame_demand_identity().expect("replacement demand");
        let published = std::cell::Cell::new(false);
        let rejected_before = state.playback_evidence_report().deliveries.rejected;

        assert_eq!(
            state.finalize_already_visible_frame_presentation(
                Some(stale),
                Instant::now(),
                FramePresentationPublication::prepared(|| published.set(true)),
            ),
            FramePresentationDisposition::LostAuthority
        );
        assert!(!published.get());
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(replacement)
        );
        assert_eq!(
            state.playback_evidence_report().deliveries.rejected,
            rejected_before
        );
    }

    #[test]
    fn stale_epoch_publication_cannot_replace_current_output_or_evidence() {
        let mut state = state_with_sequence(40);
        state.set_playback_frame_running(4);
        let stale_ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("playing presentation ticket");
        let stale_epoch = state.playback_epoch();

        state.set_playback_frame_running(5);
        assert_ne!(state.playback_epoch(), stale_epoch);
        let current_identity = state
            .pending_playback_frame_demand_identity()
            .expect("seek issues a replacement demand");
        assert_ne!(current_identity, stale_ticket.identity());
        let rejected_before = state.playback_evidence_report().deliveries.rejected;
        let published = std::cell::Cell::new(false);
        let committed_at = state.playback_observation_instant_anchor;

        let disposition = state.finalize_frame_presentation_at(
            Some(stale_ticket),
            committed_at,
            FramePresentationPublication::prepared(|| published.set(true)),
        );

        assert_eq!(disposition, FramePresentationDisposition::LostAuthority);
        assert!(!published.get());
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(current_identity)
        );
        assert_eq!(
            state.playback_evidence_report().deliveries.rejected,
            rejected_before,
            "a stale epoch is retired silently and cannot pollute the replacement demand"
        );
    }

    #[test]
    fn preparation_keeps_authority_until_visibility_phase_is_checked() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        let initial = audio_device_clock_observation(
            audio_snapshot(),
            state.playback_engine.snapshot().epoch,
            state.playback_engine.monotonic_high_water(),
            false,
            audio_anchor(0),
            true,
            false,
        )
        .expect("audio clock observation");
        state
            .playback_engine
            .observe_audio_device_clock(initial)
            .expect("audio handoff");
        assert_eq!(
            state.playback_clock_master(),
            Some(ClockMaster::AudioDevice)
        );
        let mut next = initial;
        next.consumed_frames += 1_920;
        next.observed_at = initial.observed_at.checked_add(Duration::from_millis(40)).unwrap();
        state
            .playback_engine
            .observe_audio_device_clock(next)
            .expect("next frame boundary");
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("current ticket");
        let observed_at = state.playback_observation_instant_anchor + Duration::from_millis(46);
        let timestamp = state.playback_timestamp_for_observation(observed_at).unwrap();
        assert_ne!(ticket.delivery_kind_at(timestamp), FrameDeliveryKind::Late);
        assert_eq!(
            state.frame_presentation_delivery_kind_at_timestamp(ticket, timestamp),
            Some(FrameDeliveryKind::Late),
            "the stale clock estimate cannot yet prove visibility phase"
        );
        assert_eq!(
            state.preflight_frame_presentation(Some(ticket), observed_at),
            FramePresentationPreflight::MaySubmit,
            "preparing an output does not make it visible or consume its authority"
        );
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(ticket.identity())
        );
        let published = std::cell::Cell::new(false);
        let disposition = state.finalize_frame_presentation_at(
            Some(ticket),
            observed_at,
            FramePresentationPublication::prepared(|| published.set(true)),
        );
        assert!(matches!(
            disposition,
            FramePresentationDisposition::DroppedLate(_)
        ));
        assert!(
            !published.get(),
            "physical publication still enforces the phase budget"
        );
    }

    #[test]
    fn presentation_preflight_consumes_late_demand_before_gpu_submission() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("playing presentation ticket");
        let observed_at = state.playback_observation_instant_anchor + Duration::from_millis(41);
        let gpu_submitted = std::cell::Cell::new(false);

        let preflight = state.preflight_frame_presentation(Some(ticket), observed_at);
        if preflight == FramePresentationPreflight::MaySubmit {
            gpu_submitted.set(true);
        }

        assert!(matches!(
            preflight,
            FramePresentationPreflight::DroppedLate(completion)
                if completion.delivery().kind() == FrameDeliveryKind::Late
                    && completion.delivery().identity() == ticket.identity()
        ));
        assert!(
            !gpu_submitted.get(),
            "expired work must not reach the GPU Adapter"
        );
        assert_ne!(
            state.pending_playback_frame_demand_identity(),
            Some(ticket.identity()),
            "preflight owns the one terminal Late completion"
        );
        assert_eq!(state.playback_evidence_report().deliveries.late, 1);

        let unbound_published = std::cell::Cell::new(false);
        assert_eq!(
            state.preflight_frame_presentation(None, observed_at),
            FramePresentationPreflight::LostAuthority,
            "a consumed ticket does not erase the Engine-bound frame demand"
        );
        assert_eq!(
            state.finalize_frame_presentation_at(
                None,
                observed_at,
                FramePresentationPublication::prepared(|| unbound_published.set(true)),
            ),
            FramePresentationDisposition::LostAuthority
        );
        assert!(!unbound_published.get());
    }

    #[test]
    fn presentation_preflight_leaves_presentable_demand_pending_until_publication() {
        let mut state = state_with_sequence(40);
        state.set_playback_frame_running(4);
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("playing presentation ticket");
        let observed_at = state.playback_observation_instant_anchor + Duration::from_millis(10);
        let ready_before = state.playback_evidence_report().deliveries.ready;

        assert_eq!(
            state.preflight_frame_presentation(Some(ticket), observed_at),
            FramePresentationPreflight::MaySubmit
        );
        assert_eq!(
            state.pending_playback_frame_demand_identity(),
            Some(ticket.identity()),
            "preflight permission is not terminal evidence"
        );
        assert_eq!(
            state.playback_evidence_report().deliveries.ready,
            ready_before
        );

        let published = std::cell::Cell::new(false);
        assert!(matches!(
            state.finalize_frame_presentation_at(
                Some(ticket),
                observed_at,
                FramePresentationPublication::prepared(|| published.set(true))
            ),
            FramePresentationDisposition::Presented(completion)
                if completion.delivery().kind() == FrameDeliveryKind::Ready
        ));
        assert!(published.get());
        assert_eq!(
            state.playback_evidence_report().deliveries.ready,
            ready_before + 1
        );
    }

    #[test]
    fn superseded_gpu_presentation_ticket_is_silently_retired() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        let stale_ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("current presentation ticket");
        state.advance_playback_clock(Duration::from_millis(40));
        let rejected_before = state.playback_evidence_report().deliveries.rejected;

        assert_eq!(
            state.complete_frame_presentation(
                stale_ticket,
                state.playback_observation_instant_anchor,
            ),
            None
        );

        assert_eq!(
            state.playback_evidence_report().deliveries.rejected,
            rejected_before
        );
    }

    #[test]
    fn worker_deadline_projection_does_not_regrant_time_spent_before_enqueue() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        let demand_anchor = state.playback_observation_instant_anchor;
        let sampled_at = demand_anchor + Duration::from_millis(10);
        let grace_ns = state
            .playback_engine
            .pending_frame_demand()
            .expect("active playback demand")
            .late_presentation_grace_ns;
        let grace = Duration::from_nanos(grace_ns);

        let deadline_at =
            state.playback_frame_deadline_at(sampled_at).expect("projected worker deadline");

        assert_eq!(
            deadline_at,
            demand_anchor + Duration::from_millis(20) + grace,
            "the projected Adapter deadline preserves the phase budget and adds the bounded late-presentation grace"
        );
        assert_eq!(
            deadline_at.duration_since(sampled_at),
            Duration::from_millis(10) + grace
        );
    }

    #[test]
    fn bounded_recovery_deadline_is_shared_by_engine_and_preview_adapter() {
        let mut state = state_with_sequence(40);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(40));
        let original = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("original presentation ticket");
        let late_at = state.playback_observation_instant_anchor + Duration::from_secs(1);
        assert!(matches!(
            state.preflight_frame_presentation(Some(original), late_at),
            FramePresentationPreflight::DroppedLate(_)
        ));
        let snapshot = state.playback_engine.snapshot();
        let recovery_deadline = late_at + Duration::from_secs(5);

        let recovery_identity = state
            .reissue_current_frame_demand_for_recovery_at(late_at, recovery_deadline)
            .expect("reissue exact recovery picture");
        let recovery = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("recovery presentation ticket");
        assert_eq!(recovery.identity(), recovery_identity);
        assert_ne!(recovery.identity(), original.identity());
        assert_eq!(state.playback_engine.snapshot(), snapshot);
        let grace = Duration::from_nanos(
            state
                .playback_engine
                .pending_frame_demand()
                .expect("pending recovery demand")
                .late_presentation_grace_ns,
        );
        assert_eq!(
            state
                .playback_frame_deadline_at(late_at)
                .expect("projected recovery work deadline"),
            recovery_deadline + grace
        );
        assert_eq!(
            state.finalize_frame_presentation_at_for_test(
                Some(original),
                late_at,
                FramePresentationPublication::prepared(|| {})
            ),
            FramePresentationDisposition::LostAuthority
        );
        assert!(matches!(
            state.finalize_frame_presentation_at_for_test(
                Some(recovery),
                recovery_deadline - Duration::from_millis(1),
                FramePresentationPublication::prepared(|| {})
            ),
            FramePresentationDisposition::Presented(_)
        ));
    }

    #[test]
    fn advance_playback_clock_reaches_end_and_pauses() {
        let mut state = state_with_sequence(5);
        play_ready(&mut state);

        let outcome = state.advance_playback_clock(Duration::from_secs(1));

        assert_eq!(outcome.status, PlaybackAdvanceStatus::ReachedEnd);
        assert_eq!(outcome.current_frame, 4);
        assert_eq!(state.current_frame(), 4);
        assert!(!state.is_playing());
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Ended
        );
    }

    #[test]
    fn play_after_reaching_end_restarts_from_zero() {
        let mut state = state_with_sequence(5);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_secs(1));

        play_ready(&mut state);

        assert_eq!(state.current_frame(), 0);
        assert!(state.is_playing());
    }

    #[test]
    fn seek_starts_a_new_epoch_and_reanchors_subframe_time() {
        let mut state = state_with_sequence(30);
        play_ready(&mut state);
        state.advance_playback_clock(Duration::from_millis(20));
        let old_epoch = state.playback_engine.snapshot().epoch;

        state.seek(10).expect("seek");
        let outcome = state.advance_playback_clock(Duration::from_millis(20));

        assert_eq!(outcome.status, PlaybackAdvanceStatus::WaitingForFrame);
        assert_eq!(state.current_frame(), 10);
        assert_eq!(
            state.playback_engine.snapshot().epoch.get(),
            old_epoch.get() + 1
        );
        assert!(state.playback_engine.pending_frame_demand().is_some());
    }

    #[test]
    fn completion_for_pre_seek_demand_cannot_mutate_new_session() {
        let mut state = state_with_sequence(30);
        state.play().expect("play");
        let old_identity =
            state.pending_playback_frame_demand_identity().expect("priming demand identity");

        state.seek(10).expect("seek");
        let before = state.playback_engine.snapshot();
        let accepted = state.observe_frame_delivery_candidate(
            FrameDeliveryCandidate::for_demand(old_identity, FrameDeliveryKind::Ready),
            Instant::now(),
        );

        assert!(!accepted);
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(before.state, TransportState::Priming);
    }

    #[test]
    fn successive_seeks_preserve_latest_paused_intent_and_reject_old_ready() {
        let mut state = state_with_sequence(30);
        play_ready(&mut state);
        state.seek(0).expect("seek to Timeline origin");
        let origin = state.pending_playback_frame_demand_identity().unwrap();
        state.seek(10).expect("replace with nonzero intent");
        let intermediate = state.pending_playback_frame_demand_identity().unwrap();
        state.pause().expect("pause the latest intent");
        state.seek(3).expect("seek while paused");
        assert_eq!(state.current_frame(), 3);
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Paused
        );
        let before = state.playback_engine.snapshot();
        let observed_at = state.playback_observation_instant_anchor;
        for stale in [origin, intermediate] {
            assert!(!state.observe_frame_delivery_candidate(
                FrameDeliveryCandidate::for_demand(stale, FrameDeliveryKind::Ready),
                observed_at,
            ));
            assert_eq!(state.playback_engine.snapshot(), before);
        }
        play_ready(&mut state);
        assert_eq!(state.current_frame(), 3);
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Playing
        );
    }

    #[test]
    fn seek_records_preview_access_source() {
        let mut state = state_with_sequence(30);

        state.seek_with_source(12, TimelineSeekSource::PointerDrag).expect("seek");
        assert_eq!(state.current_frame(), 12);
        assert_eq!(
            state.last_timeline_seek_source,
            TimelineSeekSource::PointerDrag
        );

        state.seek(18).expect("seek");
        assert_eq!(state.current_frame(), 18);
        assert_eq!(state.last_timeline_seek_source, TimelineSeekSource::Settled);
    }

    #[test]
    fn pause_stop_and_reached_end_settle_preview_access_source() {
        let mut state = state_with_sequence(5);

        state.seek_with_source(2, TimelineSeekSource::PointerDrag).expect("seek");
        state.play().expect("play");
        state.pause().expect("pause");
        assert_eq!(state.last_timeline_seek_source, TimelineSeekSource::Settled);

        state.seek_with_source(3, TimelineSeekSource::PointerDrag).expect("seek");
        state.stop().expect("stop");
        assert_eq!(state.last_timeline_seek_source, TimelineSeekSource::Settled);

        state.seek_with_source(4, TimelineSeekSource::PointerDrag).expect("seek");
        state.play().expect("play");
        let outcome = state.advance_playback_clock(Duration::from_secs(2));
        assert_eq!(outcome.status, PlaybackAdvanceStatus::ReachedEnd);
        assert_eq!(state.last_timeline_seek_source, TimelineSeekSource::Settled);
    }

    #[test]
    fn playback_next_wake_deadline_is_bounded_while_playing() {
        let mut state = state_with_sequence(30);
        play_ready(&mut state);

        let deadline = state.playback_next_wake_deadline().expect("next playback wake");

        assert!(deadline - state.playback_observation_instant_anchor <= MAX_PLAYBACK_WAKE_DELAY);
    }

    #[test]
    fn playback_next_wake_deadline_keeps_unpresented_priming_bounded() {
        let mut state = state_with_sequence(30);
        state.play().expect("play");
        assert!(state.is_playback_priming());

        let deadline = state
            .playback_next_wake_deadline()
            .expect("priming fallback must schedule a wake");

        assert!(deadline - state.playback_observation_instant_anchor <= MAX_PLAYBACK_WAKE_DELAY);
    }

    #[test]
    fn playback_wake_stays_due_when_adapter_processing_ages_the_observation() {
        let mut state = state_with_sequence(30);
        play_ready(&mut state);
        let anchor = state.playback_observation_instant_anchor;
        let deadline = state.playback_next_wake_deadline().expect("frame boundary wake");
        let delayed_adapter_now = deadline + Duration::from_millis(25);
        let relative = state.playback_next_wake().expect("same Engine wake").after();
        assert!(delayed_adapter_now + relative > deadline);
        assert_eq!(state.playback_next_wake_deadline(), Some(deadline));
        assert!(deadline < delayed_adapter_now);
        assert_eq!(state.playback_observation_instant_anchor, anchor);
        state.pause().expect("pause");
        assert_eq!(state.playback_next_wake_deadline(), None);
    }

    #[test]
    fn playback_wake_uses_the_complete_owner_observation_mapping() {
        let mut state = state_with_sequence(30);
        play_ready(&mut state);
        let origin = state.playback_observation_instant_anchor;
        let deadline = state.playback_next_wake_deadline().expect("frame wake");
        state.advance_playback_clock_at(origin + Duration::from_millis(10));
        let high_water = state.playback_engine.monotonic_high_water().duration_since_origin();
        // The same clock mapping represented by an earlier observation pair.
        // Engine high-water and the projection anchor need not be identical.
        state.reanchor_playback_observation_projection_at(
            origin + Duration::from_millis(5),
            MonotonicTimestamp::from_duration(high_water - Duration::from_millis(5)),
        );
        assert_eq!(state.playback_next_wake_deadline(), Some(deadline));
    }

    #[test]
    fn playback_wake_delay_preserves_submillisecond_phase_deadlines() {
        assert_eq!(
            clamp_playback_wake_delay(Duration::from_micros(250)),
            Duration::from_micros(250)
        );
        assert_eq!(clamp_playback_wake_delay(Duration::ZERO), Duration::ZERO);
        assert_eq!(
            clamp_playback_wake_delay(Duration::from_secs(1)),
            MAX_PLAYBACK_WAKE_DELAY
        );
    }

    #[test]
    fn absolute_clock_continues_after_unpresented_priming_budget_expires() {
        let mut state = state_with_sequence(30);
        state.play().expect("play");
        let observation_anchor = state.playback_observation_instant_anchor;

        let advance =
            state.advance_playback_clock_at(observation_anchor + Duration::from_millis(1_600));

        assert_eq!(advance.status, PlaybackAdvanceStatus::Advanced);
        assert!(
            state.current_frame() > 0,
            "the clock must continue after the unpresented priming budget expires"
        );
        assert!(state.pending_playback_frame_demand_identity().is_some());
    }

    #[test]
    fn absolute_clock_observation_does_not_recount_viewer_completion_interval() {
        let mut state = state_with_sequence(30);
        play_ready(&mut state);
        let observation_origin = state.playback_observation_instant_anchor;
        let playback_origin = state.playback_observation_time_anchor;

        state.advance_playback_clock_at(observation_origin + Duration::from_millis(40));
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("next-frame presentation ticket");
        state
            .complete_frame_presentation(ticket, observation_origin + Duration::from_millis(45))
            .expect("on-time Viewer completion");

        state.advance_playback_clock_at(observation_origin + Duration::from_millis(50));

        assert_eq!(
            state.playback_engine.monotonic_high_water(),
            playback_origin
                .checked_add(Duration::from_millis(50))
                .expect("bounded expected timestamp"),
            "the next absolute tick must not add its pre-completion interval twice"
        );
    }

    #[test]
    fn first_clock_tick_adopts_observed_priming_high_water_without_double_counting() {
        let mut state = state_with_sequence(30);
        state.play().expect("play");
        let observation_anchor = state.playback_observation_instant_anchor;
        let ticket = state
            .playback_frame_presentation_ticket(FramePresentationQuality::Ready)
            .expect("priming ticket");

        assert!(state
            .complete_frame_presentation(ticket, observation_anchor + Duration::from_millis(5))
            .is_some());
        let priming_completed_at = observation_anchor + Duration::from_millis(17);
        let demand = state.playback_engine.frame_demand().expect("priming demand").identity();
        assert!(state.observe_video_preroll_at_wall(
            demand,
            0,
            0,
            true,
            mondrian_playback::VideoPrerollSuccessor::Ready,
            priming_completed_at
        ));
        assert_eq!(
            state.playback_engine.monotonic_high_water(),
            MonotonicTimestamp::from_duration(Duration::from_millis(17))
        );
        assert_eq!(
            state.playback_evidence_now,
            MonotonicTimestamp::from_duration(Duration::from_millis(17))
        );

        let stationary = state.advance_playback_clock_at(priming_completed_at);
        assert_eq!(stationary.status, PlaybackAdvanceStatus::WaitingForFrame);
        assert_eq!(
            state.playback_engine.monotonic_high_water(),
            MonotonicTimestamp::from_duration(Duration::from_millis(17))
        );
        assert_eq!(
            state.playback_next_wake_deadline(),
            Some(priming_completed_at + Duration::from_millis(40))
        );

        let subframe =
            state.advance_playback_clock_at(priming_completed_at + Duration::from_millis(3));
        assert_eq!(subframe.status, PlaybackAdvanceStatus::WaitingForFrame);
        assert_eq!(
            state.playback_next_wake_deadline(),
            Some(priming_completed_at + Duration::from_millis(40))
        );

        let boundary =
            state.advance_playback_clock_at(priming_completed_at + Duration::from_millis(40));
        assert_eq!(boundary.status, PlaybackAdvanceStatus::Advanced);
        assert_eq!(state.current_frame(), 1);
    }
    // These are App/Media host-model controls. They execute the real serial
    // PCM worker and product transport consumers, not a third-party plugin.
    mod restricted_origin_product_controls {
        use super::*;

        type Requests = Arc<parking_lot::Mutex<Vec<mondrian_media::AudioPcmRenderRequest>>>;

        struct RestrictedOriginRenderer {
            requests: Requests,
        }

        impl AudioPcmRenderer for RestrictedOriginRenderer {
            fn bind_native_child_settlement(
                &self,
                _: &mondrian_core::NativeChildSettlementRegistrar,
            ) -> Result<(), mondrian_core::NativeChildSettlementError> {
                Ok(()) // This closed PCM recording model owns no native child.
            }

            fn render(
                &self,
                request: mondrian_media::AudioPcmRenderRequest,
                _cancellation: &mondrian_core::ExecutionCancellationToken,
            ) -> mondrian_core::Result<mondrian_media::AudioPcmRenderOutcome> {
                self.requests.lock().push(request);
                Ok(mondrian_media::AudioPcmRenderOutcome::Rendered(
                    mondrian_media::AudioBuffer::silent(
                        request.sample_rate,
                        request.channel_layout,
                        request.frame_count,
                    ),
                ))
            }
        }

        fn active_source(
            duration_frames: i64,
        ) -> (
            AppState,
            Arc<parking_lot::Mutex<NativeHoldPlatformState>>,
            Requests,
        ) {
            let mut state = state_with_sequence(duration_frames);
            play_ready(&mut state);
            assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
            let mut snapshot = audio_snapshot();
            snapshot.active = false;
            snapshot.buffered_frames = 0;
            snapshot.callback_consumed_frames = 0;
            snapshot.active_callback_consumed_frames = 0;
            // Media needs idle callback timing before it can activate real PCM.
            // Keep consumption at zero and make the activation lead exactly zero.
            snapshot.callback_count = 1;
            snapshot.last_callback_playback_delay = Some(Duration::ZERO);
            snapshot.last_callback_age = Some(Duration::ZERO);
            snapshot.active_duration = None;
            let output = Arc::new(parking_lot::Mutex::new(NativeHoldPlatformState {
                snapshot,
                revision: 0,
                acknowledged: 0,
                auto_acknowledge: true,
                queued: 0,
            }));
            let config = mondrian_media::AudioPlaybackConfig {
                chunk_frames: 4_096,
                preroll_frames: 4_096,
                high_watermark_frames: 8_192,
                max_in_flight: 1,
                ..mondrian_media::AudioPlaybackConfig::product_default()
            };
            state.audio_playback = AppAudioPlayback::Available(Box::new(
                AudioPlayback::with_output(
                    config,
                    Box::new(NativeHoldPlatformOutput(Arc::clone(&output))),
                )
                .expect("owned model output"),
            ));
            let requests: Requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
            state
                .audio_playback
                .prepare(
                    audio_anchor(0),
                    Arc::new(RestrictedOriginRenderer { requests: Arc::clone(&requests) }),
                    AudioPcmContinuityModel::GenerationStateFromOrigin(audio_anchor(0)),
                    None,
                )
                .expect("prepare the constrained source at its declared origin");
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let poll = state
                    .audio_playback
                    .poll(AudioPlaybackMode::Consume, audio_anchor(0))
                    .expect("actual serial PCM admission");
                for event in poll.events {
                    state.handle_audio_playback_event(event, Instant::now()).unwrap();
                }
                if output.lock().snapshot.active {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "serial PCM did not activate the output"
                );
                std::thread::yield_now();
            }
            assert!(
                output.lock().queued > 0,
                "activation uses actually rendered PCM"
            );
            assert_eq!(
                state.audio_playback_snapshot().media_anchor,
                Some(audio_anchor(0))
            );
            assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
            (state, output, requests)
        }

        fn assert_retired_without_reentry(
            state: &mut AppState,
            output: &parking_lot::Mutex<NativeHoldPlatformState>,
            requests: &Requests,
        ) {
            assert!(
                !output.lock().snapshot.active,
                "the actual App caller must close output"
            );
            // Fixed-step advance can leave the test's wall projection in the future.
            // Join the real pump observation to the unchanged Engine high-water mark.
            state.reanchor_playback_observation_projection(Instant::now());
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                state.pump_audio_output().expect("retirement must not retry an illegal Enter");
                let snapshot = state.audio_playback_snapshot();
                if snapshot.in_flight == 0 && output.lock().queued == 0 {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "retired PCM did not settle after callback Ack"
                );
                std::thread::yield_now();
            }
            // A later ordinary owner turn must not reactivate or replay origin zero.
            for _ in 0..3 {
                state.pump_audio_output().expect("settled retirement remains pollable");
                assert!(!output.lock().snapshot.active);
                assert_eq!(output.lock().queued, 0);
            }
            assert_eq!(
                requests
                    .lock()
                    .iter()
                    .filter(|request| matches!(
                        request.continuity,
                        mondrian_media::AudioPcmContinuity::Enter(_)
                    ))
                    .map(|request| request.start_sample)
                    .collect::<Vec<_>>(),
                vec![0],
                "retirement cannot Enter at the nonzero anchor or secretly replay zero"
            );
            assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        }

        #[test]
        fn pause_at_nonzero_retires_constrained_pcm_without_fresh_entry() {
            let (mut state, output, requests) = active_source(20);
            state.advance_playback_clock(Duration::from_millis(100));
            assert!(
                state.current_frame() > 0,
                "exercise a genuinely nonzero Pause"
            );
            state
                .pause()
                .expect("Pause must stop consumption without requiring a fresh Enter");
            assert_eq!(
                state.playback_engine.snapshot().state,
                TransportState::Paused
            );
            assert_retired_without_reentry(&mut state, &output, &requests);
        }

        #[test]
        fn reached_end_retires_constrained_pcm_before_later_idle_poll() {
            let (mut state, output, requests) = active_source(5);
            let outcome = state.advance_playback_clock(Duration::from_secs(1));
            assert_eq!(outcome.status, PlaybackAdvanceStatus::ReachedEnd);
            assert_eq!(state.current_frame(), 4);
            assert_eq!(
                state.playback_engine.snapshot().state,
                TransportState::Ended
            );
            assert_retired_without_reentry(&mut state, &output, &requests);
        }

        #[test]
        fn cached_audio_sample_from_before_authoring_reanchor_cannot_acquire_clock() {
            let (mut state, output, _requests) = active_source(20);
            let captured_at = state.playback_observation_instant_anchor;
            {
                let mut owned = output.lock();
                owned.snapshot = RealtimeAudioOutputSnapshot {
                    captured_at,
                    last_callback_age: Some(Duration::ZERO),
                    ..audio_snapshot()
                };
            }
            let cached = state.audio_playback_snapshot();
            assert!(cached.activation_preroll_satisfied);
            assert_eq!(cached.media_anchor, Some(audio_anchor(0)));

            // An authoring update can bind before Media's already captured PCM
            // evidence is applied. A contended device can return this same
            // immutable snapshot even when asked for a newer measurement.
            let reanchored_at = captured_at + AUDIO_CALLBACK_STALE_AFTER + Duration::from_millis(1);
            state.reanchor_playback_observation_projection(reanchored_at);
            let high_water = state.playback_engine.monotonic_high_water();
            state
                .observe_audio_output_clock(cached, reanchored_at)
                .expect("stale device evidence is aged across the App reanchor");
            assert_eq!(state.playback_observation_instant_anchor, reanchored_at);
            assert_eq!(state.playback_engine.monotonic_high_water(), high_water);
            assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
            assert!(state.playback_engine.snapshot().audio_handoff.is_none());
            assert_eq!(
                state.audio_playback_snapshot().generation,
                cached.generation
            );
        }

        #[test]
        fn rejected_device_phase_retires_constrained_pcm_without_reentry() {
            let (mut state, output, requests) = active_source(20);
            state.advance_playback_clock(Duration::from_millis(100));
            assert!(state.current_frame() > 0);
            let captured_at = state.playback_observation_instant_anchor;
            {
                let mut output = output.lock();
                output.snapshot.captured_at = captured_at;
                output.snapshot.callback_consumed_frames = 480;
                output.snapshot.active_callback_consumed_frames = 480;
                output.snapshot.callback_count = 1;
                output.snapshot.last_callback_frames = 480;
                output.snapshot.active_duration = Some(Duration::from_millis(10));
                output.snapshot.last_callback_age = Some(Duration::ZERO);
                output.snapshot.last_callback_playback_delay = Some(Duration::ZERO);
                output.snapshot.last_callback_playback_delay_uncertainty = Some(Duration::ZERO);
            }
            let audio = state.audio_playback_snapshot();
            assert_eq!(audio.media_anchor, Some(audio_anchor(0)));
            state
                .observe_audio_output_clock(audio, captured_at)
                .expect("a rejected initial device phase must retire inadmissible recovery");
            assert_eq!(state.playback_clock_master(), Some(ClockMaster::Synthetic));
            assert_eq!(
                state.playback_engine.snapshot().audio_handoff.map(|handoff| handoff.status),
                Some(mondrian_playback::AudioClockHandoffStatus::PhaseRejected),
                "the real Engine must classify the measured phase as rejected"
            );
            assert_retired_without_reentry(&mut state, &output, &requests);
        }
    }

    // Positive notices below are emitted by the actual serial Media render
    // owner. The controlled platform adapter proves software callback state,
    // not hardware/DAC behavior, and exposes no alternate playback authority.
    pub(in crate::app) struct NativeHoldPlatformState {
        snapshot: RealtimeAudioOutputSnapshot,
        revision: u64,
        acknowledged: u64,
        auto_acknowledge: bool,
        pub(in crate::app) queued: usize,
    }

    struct NativeHoldPlatformOutput(Arc<parking_lot::Mutex<NativeHoldPlatformState>>);

    #[cfg(windows)]
    mod cold_native_joint_controls;

    mod clap_port_preset_project_roundtrip;

    #[path = "cold_native_joint_controls/headless_vst3_terminal_author.rs"]
    mod headless_vst3_terminal_author;
    mod native_author_test_support;

    mod author_audio_admission_contracts;
    mod author_audio_reconciliation_contracts;
    pub(in crate::app) mod project_close_audio_contracts;
    mod source_close_admission_contracts;

    mod native_settlement_queue_controls {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct DropProbe {
            created: AtomicUsize,
            entered: AtomicUsize,
            processed: AtomicUsize,
            dropped: parking_lot::Mutex<Vec<(std::thread::ThreadId, Option<String>)>>,
        }

        struct Resolver(Arc<DropProbe>);
        struct Factory(Arc<DropProbe>);
        struct Processor(Arc<DropProbe>);
        impl mondrian_audio::AudioProcessorResolver for Resolver {
            fn prepare(
                &self,
                _: mondrian_audio::AudioProcessorPrepareRequest<'_>,
            ) -> Result<
                Arc<dyn mondrian_audio::AudioProcessorFactory>,
                mondrian_audio::AudioProcessorHostError,
            > {
                Ok(Arc::new(Factory(self.0.clone())))
            }
        }
        impl mondrian_audio::AudioProcessorFactory for Factory {
            fn native_child_settlement_requirement(
                &self,
            ) -> mondrian_core::NativeChildSettlementRequirement {
                mondrian_core::NativeChildSettlementRequirement::NotApplicable
            }
            fn execution_contract(&self) -> mondrian_audio::AudioProcessorExecutionContract {
                mondrian_audio::AudioProcessorExecutionContract::stateless()
            }
            fn create(
                &self,
                _: Option<&mondrian_core::NativeChildSettlementRegistrar>,
            ) -> Result<
                Box<dyn mondrian_audio::AudioProcessor>,
                mondrian_audio::AudioProcessorHostError,
            > {
                self.0.created.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Processor(self.0.clone())))
            }
        }
        impl mondrian_audio::AudioProcessor for Processor {
            fn bind_native_child_settlement(
                &mut self,
                _: &mondrian_core::NativeChildSettlementRegistrar,
            ) -> Result<
                mondrian_core::NativeChildSettlementBinding,
                mondrian_core::NativeChildSettlementError,
            > {
                Ok(mondrian_core::NativeChildSettlementBinding::NotApplicable)
            }
            fn enter_state(
                &mut self,
                _: i64,
            ) -> Result<(), mondrian_audio::AudioProcessorHostError> {
                self.0.entered.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn process(
                &mut self,
                _: mondrian_audio::AudioProcessorProcessContext,
                _: &mut dyn mondrian_audio::AudioProcessorAudioIo,
                _: mondrian_audio::AudioParameterEventBatch<'_>,
            ) -> Result<(), mondrian_audio::AudioProcessorHostError> {
                self.0.processed.fetch_add(1, Ordering::SeqCst);
                panic!("the lifecycle-only queue control must not schedule PCM")
            }
        }
        impl Drop for Processor {
            fn drop(&mut self) {
                let current = std::thread::current();
                self.0.dropped.lock().push((current.id(), current.name().map(str::to_owned)));
            }
        }

        fn observe_refused_timeline_request(retain_external: bool) {
            let directory = tempfile::tempdir().expect("private author/library fixture");
            let library =
                AssetLibrary::open(directory.path().join("library")).expect("actual Asset Library");
            let mut sequence = Sequence::new("App request queue ownership");
            let processor = mondrian_timeline::audio::AudioProcessorInstance::built_in(
                mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
                1,
            );
            let instance = processor.id;
            sequence.audio_program.outputs[0].strip.pre_fader.processors.push(processor);
            let sequence_id = sequence.id;
            let output_id = sequence.audio_program.outputs[0].id;
            let programs: Arc<[mondrian_audio::NativeAudioAuthorProgram]> =
                vec![mondrian_audio::NativeAudioAuthorProgram {
                    sequence: sequence_id,
                    program: Arc::new(
                        mondrian_audio::compile_audio_program(
                            &sequence,
                            mondrian_audio::AudioCompileRequest {
                                output_id,
                                audition: mondrian_audio::AudioAuditionOverlay::default(),
                            },
                        )
                        .expect("actual immutable Program"),
                    ),
                }]
                .into();
            let document = mondrian_project::ProjectDocument::new(
                "queue ownership",
                mondrian_timeline::SequenceCollection::new(sequence.clone()),
                mondrian_core::ProjectColorEnvironment::default(),
                mondrian_timeline::SequenceSettings::default(),
                mondrian_core::ProjectSettings::default(),
            );
            let author = mondrian_editor_state::AuthoringSession::new_unsaved(
                document,
                directory.path().join("project.mdp"),
                directory.path().to_owned(),
                library.clone(),
            )
            .expect("actual Authoring Session snapshot");
            let snapshot = Arc::new(author.execution_snapshot());
            let probe = Arc::new(DropProbe::default());
            let resolver = Resolver(probe.clone());
            let renderer = Arc::new(
                TimelineAudioPcmRenderer::new_with_processor_resolver(
                    sequence,
                    Vec::new(),
                    library,
                    Arc::new(AudioSourceCache::new(48_000)),
                    mondrian_audio::AudioRuntimeResourceGrant::new(
                        64,
                        512 * 1024 * 1024,
                        128 * 1024 * 1024,
                    ),
                    mondrian_audio::AudioAuditionOverlay::default(),
                    48_000,
                    AudioChannelLayout::Stereo,
                    4,
                    &resolver,
                    None,
                )
                .expect("actual Timeline/Delivery/Runtime ordinary resolver seam"),
            );
            assert_eq!(probe.created.load(Ordering::SeqCst), 1);
            let weak = Arc::downgrade(&renderer);
            let mut output_snapshot = audio_snapshot();
            output_snapshot.active = false;
            output_snapshot.buffered_frames = 0;
            let output = Arc::new(parking_lot::Mutex::new(NativeHoldPlatformState {
                snapshot: output_snapshot,
                revision: 0,
                acknowledged: 0,
                auto_acknowledge: true,
                queued: 0,
            }));
            let mut playback = AppAudioPlayback::Available(Box::new(
                AudioPlayback::with_output(
                    mondrian_media::AudioPlaybackConfig {
                        chunk_frames: 4,
                        preroll_frames: 4,
                        high_watermark_frames: 8,
                        max_in_flight: 1,
                        ..mondrian_media::AudioPlaybackConfig::product_default()
                    },
                    Box::new(NativeHoldPlatformOutput(output.clone())),
                )
                .expect("real Media workers with software output only"),
            ));
            playback
                .prepare(
                    audio_anchor(0),
                    renderer.clone(),
                    renderer.continuity_model(),
                    None,
                )
                .expect("original Media Source/claim admission");
            let verifier = renderer
                .owner_installation_verifier()
                .expect("actual Runtime forwarding of original Media verifier");
            let claim = verifier.current_claim().expect("actual installed Source claim");

            // Deliberately ineligible native-author DTO. Only its installation
            // generation comes from the real Source; these IDs grant no actual
            // native target or Delivered/Plan/Ack permission. The real App Ack
            // must refuse it because no author snapshot/producer was bound.
            let root_plan = mondrian_core::AudioPreparedPlanId::new();
            let root_session = mondrian_core::AudioRenderSessionId::new();
            let target = mondrian_core::NativeAudioEditorTarget {
                root_plan,
                root_session,
                local_plan: root_plan,
                local_session: root_session,
                instance,
                owner: mondrian_core::NativeAudioEditorOccurrenceOwner::Output(output_id),
                insertion: mondrian_core::NativeAudioEditorInsertion::PreFader,
                continuity_epoch: None,
                binding: mondrian_core::AudioProcessorBindingId::new(),
                installed_generation: claim.generation(),
            };
            let proposal = mondrian_core::NativeAudioAuthorProposal::project(
                target,
                sequence_id,
                1,
                mondrian_core::NativeAudioAuthorBoundaryFacts {
                    completion: mondrian_core::NativeAudioAuthorCompletion::Nonterminal,
                    open_parameter_edits: 0,
                    group_depth: 1,
                },
                vec![mondrian_core::NativeAudioAuthorCallback::GroupStarted],
                None,
            )
            .expect("bounded negative DTO, never a synthetic native Source");
            let request = renderer.native_author_handoff_request(
                proposal.clone(),
                target,
                snapshot,
                programs,
                mondrian_media::AudioPcmNativeAuthorHandoffIntent::Acknowledge,
            );
            let erased: Arc<dyn AudioPcmRenderer> = renderer.clone();
            assert!(Arc::ptr_eq(request.renderer(), &erased));
            drop(erased);
            let external = retain_external.then(|| renderer.clone());
            assert!(playback
                .request_native_audio_author_handoff(request)
                .expect("original App wrapper/Media queue admission"));
            drop(renderer);
            assert!(probe.dropped.lock().is_empty());

            let deadline = Instant::now() + Duration::from_secs(2);
            let mut refused = false;
            while Instant::now() < deadline && !refused {
                let poll = playback
                    .poll(AudioPlaybackMode::Idle, audio_anchor(0))
                    .expect("original serial completion path");
                for event in poll.events {
                    if let AudioPlaybackEvent::NativeAuthorHandoffObserved {
                        proposal: completed,
                        status,
                        ..
                    } = event
                    {
                        assert!(completed.same_retained_proposal(&proposal));
                        assert_eq!(
                            status,
                            mondrian_media::AudioPcmNativeAuthorHandoffStatus::Refused(
                                mondrian_media::AudioPcmNativeAuthorHandoffRefusal::Superseded,
                            ),
                            "real App Ack refused before any author install/native operation"
                        );
                        refused = true;
                    }
                }
                if !refused {
                    std::thread::yield_now();
                }
            }
            assert!(
                refused,
                "must observe executed typed refusal before shutdown, not cancellation"
            );
            assert!(
                weak.upgrade().is_some(),
                "installed Media source still owns the Timeline"
            );
            assert_eq!(probe.entered.load(Ordering::SeqCst), 0);
            assert_eq!(probe.processed.load(Ordering::SeqCst), 0);
            assert_eq!(output.lock().queued, 0);
            let caller = std::thread::current().id();
            let evidence = playback.shutdown_and_wait(48_000);
            if retain_external {
                assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
                assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
                assert!(!evidence.all_workers_terminated());
                assert!(weak.upgrade().is_some());
                assert!(
                    probe.dropped.lock().is_empty(),
                    "external alias retains real Runtime"
                );
                drop(external);
                assert!(weak.upgrade().is_none());
                let dropped = probe.dropped.lock();
                assert_eq!(dropped.len(), 1);
                assert_eq!(
                    dropped[0].0, caller,
                    "late alias release is outside the receipt"
                );
                assert!(
                    !evidence.all_workers_terminated(),
                    "no retrospective repair"
                );
            } else {
                assert!(evidence.all_workers_terminated(), "{evidence:?}");
                assert!(weak.upgrade().is_none());
                let dropped = probe.dropped.lock();
                assert_eq!(
                    dropped.len(),
                    1,
                    "actual exclusive processor retired exactly once"
                );
                assert_ne!(dropped[0].0, caller);
                assert_eq!(
                    dropped[0].1.as_deref(),
                    Some("mondrian-audio-render-retirement")
                );
            }
        }

        #[test]
        fn timeline_refused_handoff_queue_retires_runtime_before_shutdown_receipt() {
            observe_refused_timeline_request(false);
        }

        #[test]
        fn timeline_refused_handoff_external_alias_keeps_shutdown_unresolved() {
            observe_refused_timeline_request(true);
        }
    }

    #[test]
    fn product_audio_renderer_uses_available_playback_quantum_and_skips_unavailable() {
        struct Resolver(parking_lot::Mutex<Vec<usize>>);
        impl mondrian_audio::AudioProcessorResolver for Resolver {
            fn native_child_settlement_requirement(
                &self,
            ) -> mondrian_core::NativeChildSettlementRequirement {
                // The only prepare branch directly forwards to the host built-in resolver.
                mondrian_core::NativeChildSettlementRequirement::NotApplicable
            }

            fn prepare(
                &self,
                request: mondrian_audio::AudioProcessorPrepareRequest<'_>,
            ) -> Result<
                Arc<dyn mondrian_audio::AudioProcessorFactory>,
                mondrian_audio::AudioProcessorHostError,
            > {
                assert!(request.native_child_settlement_registrar().is_some());
                self.0.lock().push(request.render_contract().max_block_frames);
                mondrian_audio::BuiltInAudioProcessorResolver.prepare(request)
            }
        }
        let mut state = state_with_sequence(20);
        assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        let mut sequence = state.active_sequence().expect("Sequence").clone();
        sequence.audio_program.outputs[0].strip.pre_fader.processors.push(
            mondrian_timeline::audio::AudioProcessorInstance::built_in(
                mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
                1,
            ),
        );
        state.test_set_sequence(Some(sequence));
        let mut snapshot = audio_snapshot();
        snapshot.active = false;
        snapshot.buffered_frames = 0;
        let output = Arc::new(parking_lot::Mutex::new(NativeHoldPlatformState {
            snapshot,
            revision: 0,
            acknowledged: 0,
            auto_acknowledge: true,
            queued: 0,
        }));
        let config = mondrian_media::AudioPlaybackConfig {
            chunk_frames: 7,
            ..mondrian_media::AudioPlaybackConfig::product_default()
        };
        state.audio_playback = AppAudioPlayback::Available(Box::new(
            AudioPlayback::with_output(config, Box::new(NativeHoldPlatformOutput(output)))
                .expect("owned platform output"),
        ));
        let resolver = Arc::new(Resolver(parking_lot::Mutex::new(Vec::new())));
        state.audio_processor_resolver = resolver.clone();
        assert_eq!(state.audio_playback.render_chunk_frames(), Some(7));
        let prepared = state
            .audio_playback_renderer("quantum control")
            .expect("actual App consumer")
            .expect("selected processor needs execution");
        assert_eq!(*resolver.0.lock(), vec![7]);
        drop(prepared);
        assert!(state.audio_playback.shutdown_and_wait(48_000).all_workers_terminated());
        assert_eq!(state.audio_playback.render_chunk_frames(), None);
        assert!(state
            .audio_playback_renderer("unavailable quantum control")
            .expect("unavailable remains inactive")
            .is_none());
        assert_eq!(
            *resolver.0.lock(),
            vec![7],
            "inactive path prepares nothing"
        );
    }

    fn observe_cold_product_renderer(fail_unknown: bool) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Resolver {
            calls: AtomicUsize,
            fail_unknown: bool,
        }
        impl mondrian_audio::AudioProcessorResolver for Resolver {
            fn native_child_settlement_requirement(
                &self,
            ) -> mondrian_core::NativeChildSettlementRequirement {
                if self.fail_unknown {
                    mondrian_core::NativeChildSettlementRequirement::Unavailable
                } else {
                    mondrian_core::NativeChildSettlementRequirement::NotApplicable
                }
            }

            fn prepare(
                &self,
                request: mondrian_audio::AudioProcessorPrepareRequest<'_>,
            ) -> Result<
                Arc<dyn mondrian_audio::AudioProcessorFactory>,
                mondrian_audio::AudioProcessorHostError,
            > {
                assert!(
                    request.native_child_settlement_registrar().is_some(),
                    "the actual App constructor must observe before resolver entry"
                );
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_unknown {
                    Err(mondrian_audio::AudioProcessorHostError::InvalidContract(
                        "cold-observation-control-original-error".to_owned(),
                    ))
                } else {
                    mondrian_audio::BuiltInAudioProcessorResolver.prepare(request)
                }
            }
        }
        let mut state = state_with_sequence(20);
        assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
        let mut sequence = state.active_sequence().unwrap().clone();
        sequence.audio_program.outputs[0].strip.pre_fader.processors.push(
            mondrian_timeline::audio::AudioProcessorInstance::built_in(
                mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
                1,
            ),
        );
        state.test_set_sequence(Some(sequence));
        let mut snapshot = audio_snapshot();
        snapshot.active = false;
        snapshot.buffered_frames = 0;
        let output = Arc::new(parking_lot::Mutex::new(NativeHoldPlatformState {
            snapshot,
            revision: 0,
            acknowledged: 0,
            auto_acknowledge: true,
            queued: 0,
        }));
        state.audio_playback = AppAudioPlayback::Available(Box::new(
            AudioPlayback::with_output(
                mondrian_media::AudioPlaybackConfig::product_default(),
                Box::new(NativeHoldPlatformOutput(output)),
            )
            .unwrap(),
        ));
        let resolver = Arc::new(Resolver { calls: AtomicUsize::new(0), fail_unknown });
        state.audio_processor_resolver = resolver.clone();
        let result = state.audio_playback_renderer("cold construction control");
        assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
        let prepared = if fail_unknown {
            let error = result.err().expect("the original resolver still refuses");
            assert!(error.to_string().contains("cold-observation-control-original-error"));
            None
        } else {
            Some(result.expect("the original constructor succeeds").expect("gain executes"))
        };
        // No prepare/commit, Source binding or render has occurred. A returned
        // cold renderer is nevertheless a live capability to own native children.
        let evidence = state.audio_playback.shutdown_and_wait(48_000);
        assert!(!evidence.all_workers_terminated());
        assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
        assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
        assert_eq!(evidence.foreign_owner_panics, 0);
        assert_eq!(evidence.foreign_owner_abandonments, 0);
        drop(prepared);
        assert!(
            !evidence.all_workers_terminated(),
            "the receipt stays immutable"
        );
    }

    #[test]
    fn product_cold_uninstalled_renderer_keeps_original_playback_scope_unresolved() {
        observe_cold_product_renderer(false);
    }

    #[test]
    fn product_cold_unknown_resolver_preserves_original_error_and_unresolved_evidence() {
        observe_cold_product_renderer(true);
    }

    impl mondrian_media::AudioOutputAdapter for NativeHoldPlatformOutput {
        fn poll(&mut self) -> Option<mondrian_media::RealtimeAudioOutputEvent> {
            None
        }

        fn enqueue(
            &mut self,
            buffer: &mondrian_media::AudioBuffer,
        ) -> Result<(), mondrian_media::RealtimeAudioOutputEnqueueError> {
            let mut state = self.0.lock();
            if buffer.sample_rate != state.snapshot.contract.sample_rate {
                return Err(
                    mondrian_media::RealtimeAudioOutputEnqueueError::SampleRateMismatch {
                        expected: state.snapshot.contract.sample_rate,
                        actual: buffer.sample_rate,
                    },
                );
            }
            if buffer.channel_layout != state.snapshot.contract.channel_layout {
                return Err(
                    mondrian_media::RealtimeAudioOutputEnqueueError::ChannelLayoutMismatch {
                        expected: state.snapshot.contract.channel_layout,
                        actual: buffer.channel_layout,
                    },
                );
            }
            let frames = buffer.frame_count();
            if frames > 96_000 - state.queued {
                return Err(
                    mondrian_media::RealtimeAudioOutputEnqueueError::InsufficientCapacity {
                        required_samples: buffer.samples.len(),
                        available_samples: (96_000 - state.queued) * 2,
                    },
                );
            }
            state.queued += frames;
            state.snapshot.buffered_frames = state.queued;
            Ok(())
        }

        fn clear(&mut self) {
            let mut state = self.0.lock();
            state.queued = 0;
            state.snapshot.buffered_frames = 0;
        }

        fn validate_deactivation(
            &self,
        ) -> Result<(), mondrian_media::RealtimeAudioOutputControlError> {
            let state = self.0.lock();
            if state.snapshot.active && state.revision == u64::MAX {
                return Err(
                    mondrian_media::RealtimeAudioOutputControlError::QuiescenceRevisionExhausted {
                        stream_generation: state.snapshot.stream_generation,
                    },
                );
            }
            Ok(())
        }

        fn deactivate(
            &self,
        ) -> Result<
            Option<mondrian_media::RealtimeAudioOutputQuiescenceToken>,
            mondrian_media::RealtimeAudioOutputControlError,
        > {
            self.validate_deactivation()?;
            let mut state = self.0.lock();
            if state.snapshot.active {
                state.revision += 1;
                state.snapshot.active = false;
            }
            if state.auto_acknowledge {
                state.acknowledged = state.revision;
            }
            Ok(Some(
                mondrian_media::RealtimeAudioOutputQuiescenceToken::new(
                    state.snapshot.stream_generation,
                    state.revision,
                ),
            ))
        }

        fn is_quiescent(
            &self,
            token: mondrian_media::RealtimeAudioOutputQuiescenceToken,
        ) -> Result<bool, mondrian_media::RealtimeAudioOutputControlError> {
            let state = self.0.lock();
            if token.stream_generation() != state.snapshot.stream_generation {
                return Err(
                    mondrian_media::RealtimeAudioOutputControlError::StreamGenerationMismatch {
                        token_generation: token.stream_generation(),
                        current_generation: state.snapshot.stream_generation,
                    },
                );
            }
            if token.revision() != state.revision {
                return Err(
                    mondrian_media::RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                        token_revision: token.revision(),
                        current_revision: state.revision,
                    },
                );
            }
            Ok(state.acknowledged == token.revision())
        }

        fn activate_after_discard(
            &self,
            token: mondrian_media::RealtimeAudioOutputQuiescenceToken,
            activation: mondrian_media::RealtimeAudioOutputActivation,
        ) -> Result<
            mondrian_media::RealtimeAudioOutputActivationOutcome,
            mondrian_media::RealtimeAudioOutputControlError,
        > {
            if !self.is_quiescent(token)? {
                return Err(
                    mondrian_media::RealtimeAudioOutputControlError::CallbackNotQuiescent {
                        revision: token.revision(),
                    },
                );
            }
            let mut state = self.0.lock();
            if state.snapshot.callback_count != activation.observed_callback_count {
                return Ok(
                    mondrian_media::RealtimeAudioOutputActivationOutcome::CallbackAdvanced {
                        discarded_frames: activation.discarded_frames,
                    },
                );
            }
            let frames = activation
                .discard_through
                .checked_sub(activation.discarded_frames)
                .ok_or(mondrian_media::RealtimeAudioOutputControlError::SampleCoordinateOverflow)?;
            if frames > state.queued {
                return Err(
                    mondrian_media::RealtimeAudioOutputControlError::InsufficientBufferedFrames {
                        requested_frames: frames,
                        buffered_frames: state.queued,
                    },
                );
            }
            state.queued -= frames;
            state.snapshot.buffered_frames = state.queued;
            state.snapshot.active = true;
            Ok(mondrian_media::RealtimeAudioOutputActivationOutcome::Activated)
        }

        fn buffered_frames(&self) -> usize {
            self.0.lock().queued
        }
        fn capacity_frames(&self) -> Option<usize> {
            Some(96_000)
        }
        fn snapshot(&self) -> Option<RealtimeAudioOutputSnapshot> {
            Some(self.0.lock().snapshot)
        }
    }

    struct NativeHoldSerialRenderer {
        successful_first: bool,
        calls: std::sync::atomic::AtomicUsize,
        entered: Arc<std::sync::atomic::AtomicBool>,
        release: Arc<std::sync::atomic::AtomicBool>,
        notice: mondrian_core::NativeAudioReprepareNotice,
    }

    impl AudioPcmRenderer for NativeHoldSerialRenderer {
        fn bind_native_child_settlement(
            &self,
            _: &mondrian_core::NativeChildSettlementRegistrar,
        ) -> Result<(), mondrian_core::NativeChildSettlementError> {
            Ok(()) // Only host-model atomics and Core notices are retained.
        }

        fn render(
            &self,
            request: mondrian_media::AudioPcmRenderRequest,
            cancellation: &mondrian_core::ExecutionCancellationToken,
        ) -> mondrian_core::Result<mondrian_media::AudioPcmRenderOutcome> {
            use std::sync::atomic::Ordering;
            let call = self.calls.fetch_add(1, Ordering::AcqRel);
            if call == 0 && self.successful_first {
                return Ok(mondrian_media::AudioPcmRenderOutcome::Rendered(
                    mondrian_media::AudioBuffer::silent(
                        request.sample_rate,
                        request.channel_layout,
                        request.frame_count,
                    ),
                ));
            }
            self.entered.store(true, Ordering::Release);
            while !self.release.load(Ordering::Acquire) && !cancellation.is_canceled() {
                std::thread::yield_now();
            }
            Ok(mondrian_media::AudioPcmRenderOutcome::DeferredForReprepare(
                self.notice,
            ))
        }
    }

    struct NativeHoldAppRelease(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for NativeHoldAppRelease {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    fn native_hold_actual_required(
        successful_first: bool,
        startup: bool,
        malformed: bool,
    ) -> (
        AppState,
        Arc<parking_lot::Mutex<NativeHoldPlatformState>>,
        AudioPlaybackEvent,
        Instant,
    ) {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let mut state = state_with_sequence(20_000);
        if startup {
            state.play().expect("startup intent");
        } else {
            play_ready(&mut state);
        }
        state.shutdown_audio_playback_and_wait();
        let mut snapshot = audio_snapshot();
        snapshot.active = false;
        snapshot.callback_consumed_frames = 0;
        snapshot.active_callback_consumed_frames = 0;
        snapshot.active_duration = None;
        snapshot.buffered_frames = 0;
        snapshot.last_callback_playback_delay = Some(Duration::ZERO);
        snapshot.last_callback_playback_delay_uncertainty = Some(Duration::ZERO);
        snapshot.last_callback_age = Some(Duration::ZERO);
        let output = Arc::new(parking_lot::Mutex::new(NativeHoldPlatformState {
            snapshot,
            revision: 0,
            acknowledged: 0,
            auto_acknowledge: true,
            queued: 0,
        }));
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let renderer: Arc<dyn AudioPcmRenderer> = Arc::new(NativeHoldSerialRenderer {
            successful_first,
            calls: AtomicUsize::new(0),
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            notice: mondrian_core::NativeAudioReprepareNotice {
                instance_id: mondrian_core::AudioProcessorInstanceId::new(),
                request: mondrian_core::NativeAudioReprepareRequest::ClapRestart,
            },
        });
        let config = mondrian_media::AudioPlaybackConfig {
            chunk_frames: 4_096,
            preroll_frames: 4_096,
            high_watermark_frames: 8_192,
            max_in_flight: 1,
            ..mondrian_media::AudioPlaybackConfig::product_default()
        };
        state.audio_playback = AppAudioPlayback::Available(Box::new(
            AudioPlayback::with_output(
                config,
                Box::new(NativeHoldPlatformOutput(Arc::clone(&output))),
            )
            .expect("actual serial renderer with owned platform output"),
        ));
        // This guard drops before AppState and releases a blocked worker even
        // when a test assertion unwinds. No thread is detached by the fixture.
        let release_guard = NativeHoldAppRelease(Arc::clone(&release));
        state
            .audio_playback
            .prepare(
                audio_anchor(0),
                renderer,
                AudioPcmContinuityModel::GenerationState,
                None,
            )
            .expect("source");
        let mode = if successful_first {
            AudioPlaybackMode::Consume
        } else {
            AudioPlaybackMode::Preroll
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::Acquire) && Instant::now() < deadline {
            let poll = state.audio_playback.poll(mode, audio_anchor(0)).expect("serial admission");
            for event in poll.events {
                state
                    .handle_audio_playback_event(event, Instant::now())
                    .expect("initial lifecycle");
            }
            std::thread::yield_now();
        }
        assert!(
            entered.load(Ordering::Acquire),
            "actual render worker did not enter deferred window"
        );
        let anchor_wall = state.playback_observation_instant_anchor;
        if successful_first {
            let active = state.audio_playback.snapshot(mode);
            assert!(active.activation_preroll_satisfied);
            assert_eq!(
                active.media_anchor,
                Some(audio_anchor(0)),
                "actual Media activation owns its anchor"
            );
            {
                let mut owned = output.lock();
                assert!(owned.snapshot.active);
                owned.snapshot.captured_at = anchor_wall;
                owned.snapshot.callback_consumed_frames = 480;
                owned.snapshot.active_callback_consumed_frames = 480;
                owned.snapshot.active_duration = Some(Duration::from_millis(10));
                owned.snapshot.last_callback_playback_delay = Some(Duration::from_millis(10));
                owned.snapshot.callback_count = 2;
            }
            let observation = audio_device_clock_observation(
                output.lock().snapshot,
                state.playback_engine.snapshot().epoch,
                state.playback_engine.monotonic_high_water(),
                false,
                active.media_anchor.expect("Media anchor"),
                true,
                false,
            )
            .expect("actual adapter initial evidence");
            state
                .playback_engine
                .observe_audio_device_clock(observation)
                .expect("qualified AudioDevice authority");
            assert_eq!(
                state.playback_clock_master(),
                Some(ClockMaster::AudioDevice)
            );
            state.advance_playback_clock_at(anchor_wall + Duration::from_millis(30));
        }
        let handled_at = anchor_wall + Duration::from_millis(40);
        {
            let mut owned = output.lock();
            owned.auto_acknowledge = false;
            owned.snapshot.captured_at = handled_at;
            if successful_first {
                owned.snapshot.callback_consumed_frames = if malformed { u64::MAX } else { 2_400 };
                owned.snapshot.active_callback_consumed_frames =
                    owned.snapshot.callback_consumed_frames;
                owned.snapshot.active_duration = Some(Duration::from_millis(50));
                owned.snapshot.callback_count = 6;
            }
        }
        release_guard.0.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        let required =
            loop {
                let poll = state
                    .audio_playback
                    .poll(mode, audio_anchor(1_440))
                    .expect("actual deferred completion");
                if let Some(event) = poll.events.into_iter().find(|event| {
                    matches!(event, AudioPlaybackEvent::NativeReprepareRequired { .. })
                }) {
                    break event;
                }
                assert!(
                    Instant::now() < deadline,
                    "typed deferred completion was not consumed"
                );
                std::thread::yield_now();
            };
        assert_eq!(
            state.audio_playback.snapshot(mode).state,
            mondrian_media::AudioPlaybackState::RepreparePending
        );
        assert_eq!(
            state.audio_playback.snapshot(mode).render_substitution_count,
            0
        );
        drop(release_guard);
        (state, output, required, handled_at)
    }

    fn native_hold_assert_frozen(state: &mut AppState) {
        let snapshot = state.playback_engine.snapshot();
        let rate = AudioSampleRate::new(48_000).expect("rate");
        let began = state.playback_engine.monotonic_high_water();
        let sample = state
            .playback_engine
            .authoritative_audio_sample_position_at(snapshot.epoch, began, rate)
            .expect("accepted phase");
        for seconds in [1, 30, 120] {
            let now = began.checked_add(Duration::from_secs(seconds)).expect("bounded wait");
            state
                .playback_engine
                .tick(now)
                .expect("existing Engine tick during pending wait");
            assert!(state.is_playing(), "native wait must retain play intent");
            assert_eq!(state.playback_engine.snapshot().epoch, snapshot.epoch);
            assert_eq!(
                state
                    .playback_engine
                    .authoritative_audio_sample_position_at(snapshot.epoch, now, rate)
                    .expect("phase"),
                sample,
                "physical audio is stopped: transport must remain at the accepted sample phase"
            );
            assert_eq!(state.playback_engine.snapshot().position, snapshot.position);
            if let Some(demand) = state.playback_engine.frame_demand() {
                assert_eq!(demand.target, snapshot.position);
            }
        }
    }

    #[test]
    fn native_author_commit_preserves_pending_generation_output_retirement_and_clock_hold() {
        let (mut state, output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual pending native owner");
        // The fixture advanced a virtual wall instant; the author commit reads
        // Instant::now(). Join that observation to the accepted Engine time.
        state.reanchor_playback_observation_projection(Instant::now());
        let before = state.playback_engine.snapshot();
        let ticket = state.playback_engine.native_audio_control_hold_ticket();
        let generation = state.audio_playback_snapshot().generation;
        let binding = state.current_audio_playback_author_binding().expect("old closure");
        let (_, commit) = state
            .authoring
            .as_mut()
            .expect("Authoring Session")
            .edit_active_sequence("native author semantic commit", |sequence| {
                sequence.audio_program.outputs[0].strip.fader_db = -6.0;
                Ok(())
            })
            .expect("accepted author transaction");
        assert_ne!(
            state.current_audio_playback_author_binding().expect("new closure"),
            binding,
            "the native transaction must actually change audible semantics"
        );
        state
            .consume_native_audio_authoring_commit(commit.expect("semantic change"), Instant::now())
            .expect("publish commit while retaining the native handoff");
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(
            state.playback_engine.native_audio_control_hold_ticket(),
            ticket
        );
        assert_eq!(state.audio_playback_snapshot().generation, generation);
        assert_eq!(
            state.audio_playback.native_control_hold_generation(),
            Some(generation)
        );
        assert_eq!(output.lock().queued, 0);
        assert!(
            state
                .playback_engine
                .next_wake(state.playback_engine.monotonic_high_water())
                .expect("exact output retirement wake")
                .is_some(),
            "the author commit cannot fabricate physical output quiescence"
        );
        native_hold_assert_frozen(&mut state);
    }

    #[test]
    fn injected_audio_observation_clock_preserves_poll_handler_and_observe_boundaries() {
        // Portable original output/DTO route only; no native fixture or device.
        let (mut state, output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state.handle_audio_playback_event(required, handled_at).unwrap();
        let at = state.playback_observation_instant_anchor;
        // Windows Instant tolerates a backward interval within one QPC tick.
        // The negative control must also fail checked_duration_since.
        let stale = at.checked_sub(Duration::from_secs(1)).unwrap();
        assert!(stale < at, "negative control must be strictly earlier");
        assert_eq!(
            stale.checked_duration_since(at),
            None,
            "negative control must exceed platform Instant tolerance"
        );
        let before = state.playback_engine.snapshot();
        let media = state.audio_playback_snapshot();
        let mut samples = 0;
        let mut observed = 0;
        let refused = state.pump_audio_output_clocked_for_test(
            &mut || {
                samples += 1;
                stale
            },
            &mut |_, _| {
                observed += 1;
            },
        );
        assert!(
            matches!(
                refused,
                Err(mondrian_core::MondrianError::ActionNotExecuted { action, reason })
                    if action == "pump_audio_output"
                        && reason == mondrian_playback::PlaybackError::NonMonotonicTimestamp.to_string()
            ),
            "stale poll time must fail before consuming a DTO"
        );
        assert_eq!(samples, 1);
        assert_eq!(observed, 0);
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(state.audio_playback_snapshot(), media);
        assert_eq!(
            media.in_flight, 0,
            "the single deferred PCM completion was consumed"
        );
        let positive_at = handled_at;
        assert!(positive_at >= at);
        assert_eq!(
            state.playback_timestamp_for_observation(positive_at).unwrap(),
            state.playback_engine.monotonic_high_water(),
            "the positive input is the fixture's current observation, without clock clamping"
        );
        let output_obligation = {
            let mut owned = output.lock();
            assert!(!owned.snapshot.active);
            assert!(!owned.auto_acknowledge);
            assert!(owned.acknowledged < owned.revision);
            assert_eq!(owned.snapshot.captured_at, positive_at);
            let obligation = (owned.snapshot.stream_generation, owned.revision);
            // The original manual mock protocol confirms the already-issued token.
            owned.acknowledged = owned.revision;
            obligation
        };
        let mut samples = 0;
        let mut observed = 0;
        state
            .pump_audio_output_clocked_for_test(
                &mut || {
                    samples += 1;
                    positive_at
                },
                &mut |_, event| {
                    assert!(matches!(
                        event,
                        AudioPlaybackEvent::NativeReprepareOutputQuiesced { .. }
                    ));
                    observed += 1;
                },
            )
            .unwrap();
        assert_eq!(observed, 1, "one actual software-output acknowledgement");
        assert_eq!(
            samples,
            observed + 2,
            "one poll, every original handler and final Observe all sample the supplied clock"
        );
        assert!(state.audio_playback.has_retained_native_reprepare());
        assert!(
            state
                .playback_engine
                .next_wake(state.playback_engine.monotonic_high_water())
                .unwrap()
                .is_none(),
            "the real acknowledgement was finalized by the original handler"
        );
        let owned = output.lock();
        assert_eq!(
            (owned.snapshot.stream_generation, owned.revision),
            output_obligation
        );
        assert_eq!(owned.acknowledged, output_obligation.1);
        assert!(!owned.snapshot.active);
    }

    #[test]
    fn retained_restart_seek_refusal_preserves_transport_media_and_author() {
        let (mut state, output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state.handle_audio_playback_event(required, handled_at).unwrap();
        let engine = state.playback_engine.snapshot();
        let clock = state.playback_engine.monotonic_high_water();
        let observation = state.playback_observation_instant_anchor;
        let frame = state.current_frame();
        let seek_source = state.last_timeline_seek_source;
        let author = state.current_audio_playback_author_binding().unwrap();
        let author_session = state.authoring_session_id();
        let retained = |state: &AppState| {
            let AppAudioPlayback::Available(playback) = &state.audio_playback else {
                panic!("actual installed Media owner")
            };
            let generation = playback.snapshot(AudioPlaybackMode::Idle).generation;
            let mut windows = Vec::new();
            let journal =
                playback.visit_native_retained_pcm(generation, audio_anchor(0), |window| {
                    windows.push((
                        window.start_sample,
                        window.first_frame,
                        window.pcm.samples.as_ptr() as usize,
                        window.pcm.samples.len(),
                        window.pcm.samples.capacity(),
                    ));
                });
            (
                playback.snapshot(AudioPlaybackMode::Idle),
                playback.native_owner_binding_status(),
                journal,
                windows,
            )
        };
        let media = retained(&state);
        assert!(
            media.2.is_ok(),
            "the original complete PCM owner must be observable"
        );
        let output_revision = output.lock().revision;
        let output_queued = output.lock().queued;
        let invalid = state.seek_with_source(-1, TimelineSeekSource::Settled).unwrap_err();
        assert!(invalid.to_string().contains("non-negative"));
        let error = state.seek_with_source(100, TimelineSeekSource::Settled).unwrap_err();
        assert!(error.to_string().contains(
            "retained native restart Source cannot be replaced or resumed under changed execution"
        ));
        assert_eq!(state.playback_engine.snapshot(), engine);
        assert_eq!(state.playback_engine.monotonic_high_water(), clock);
        assert_eq!(state.playback_observation_instant_anchor, observation);
        assert_eq!(state.current_frame(), frame);
        assert_eq!(state.last_timeline_seek_source, seek_source);
        assert_eq!(
            state.current_audio_playback_author_binding().unwrap(),
            author
        );
        assert_eq!(state.authoring_session_id(), author_session);
        assert_eq!(retained(&state), media);
        assert_eq!(output.lock().revision, output_revision);
        assert_eq!(output.lock().queued, output_queued);
        assert!(state.audio_playback.has_retained_native_reprepare());
        // This portable App fixture has no DLL/runtime claim. Actual claim
        // preservation is checked by the same-Arc Media resume controls.
    }

    #[test]
    fn retained_restart_factory_refuses_missing_exact_renderer_and_unavailable_owner() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state.handle_audio_playback_event(required, handled_at).unwrap();
        let generation = state.audio_playback.snapshot(AudioPlaybackMode::Idle).generation;
        let before = state.playback_engine.snapshot();
        // This existing host-model fixture is not the Timeline Runtime provider.
        // A C07 hold must refuse it rather than falling through to cold compile.
        assert!(state.audio_playback_renderer("retained_restart_control").is_err());
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(
            state.audio_playback.snapshot(AudioPlaybackMode::Idle).generation,
            generation
        );
        if let AppAudioPlayback::Available(playback) = &mut state.audio_playback {
            playback.begin_shutdown();
        } else {
            unreachable!();
        }
        assert!(state.audio_playback.has_retained_native_reprepare());
        assert_eq!(
            state.audio_playback.native_reprepare_pending_generation(),
            None
        );
        assert!(
            state.audio_playback_renderer("retained_restart_unavailable").is_err(),
            "unavailable fallback cannot hide the real retained owner"
        );
    }

    #[test]
    fn native_reprepare_actual_app_required_freezes_qualified_sample_and_viewer() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        assert!(
            matches!(&required, AudioPlaybackEvent::NativeReprepareRequired {
            final_output: Some(output), final_media_anchor: Some(anchor), ..
        } if output.active_callback_consumed_frames == 2_400 && *anchor == audio_anchor(0))
        );
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual Media notice");
        let epoch = state.playback_engine.snapshot().epoch;
        let phase = state
            .playback_engine
            .authoritative_audio_sample_position_at(
                epoch,
                state.playback_engine.monotonic_high_water(),
                AudioSampleRate::new(48_000).expect("rate"),
            )
            .expect("held phase");
        assert_eq!(
            phase.sample(),
            1_920,
            "2400 consumed - 480 measured delay; not rounded to video frames"
        );
        native_hold_assert_frozen(&mut state);
    }

    #[test]
    fn native_reprepare_actual_app_required_without_device_phase_retains_current_authority() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(false, false, false);
        assert!(matches!(
            &required,
            AudioPlaybackEvent::NativeReprepareRequired { final_media_anchor: None, .. }
        ));
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual Media notice without activated old source");
        native_hold_assert_frozen(&mut state);
    }

    #[test]
    fn native_reprepare_actual_app_required_cannot_expire_startup_priming() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(false, true, false);
        assert_eq!(
            state.playback_engine.snapshot().state,
            TransportState::Priming
        );
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual pending source during startup");
        native_hold_assert_frozen(&mut state);
    }

    #[test]
    fn native_reprepare_actual_app_old_required_after_reprime_is_ignored() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state
            .audio_playback
            .reprime(audio_anchor(17_000))
            .expect("new generation supersedes notice");
        let before = state.playback_engine.snapshot();
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("stale notice rejected without mutation");
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(
            state.playback_clock_master(),
            Some(ClockMaster::AudioDevice)
        );
    }

    #[test]
    fn native_reprepare_actual_app_old_required_after_source_retirement_is_ignored() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state
            .audio_playback
            .clear_source(audio_anchor(17_000))
            .expect("retire actual pending owner");
        let before = state.playback_engine.snapshot();
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("retired notice rejected without mutation");
        assert_eq!(state.playback_engine.snapshot(), before);
    }

    #[test]
    fn native_reprepare_actual_app_unusable_provisional_counter_still_freezes() {
        let (mut state, _output, required, handled_at) =
            native_hold_actual_required(true, false, true);
        assert!(
            matches!(&required, AudioPlaybackEvent::NativeReprepareRequired { final_output: Some(output), .. }
            if output.active_callback_consumed_frames == u64::MAX)
        );
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("invalid counter does not abandon native hold");
        native_hold_assert_frozen(&mut state);
    }

    fn native_hold_actual_quiesced(
        state: &mut AppState,
        output: &Arc<parking_lot::Mutex<NativeHoldPlatformState>>,
        captured_at: Instant,
        consumed: u64,
    ) -> AudioPlaybackEvent {
        {
            let mut owned = output.lock();
            owned.snapshot.captured_at = captured_at;
            owned.snapshot.callback_consumed_frames = consumed;
            owned.snapshot.active_callback_consumed_frames = consumed;
            owned.snapshot.active_duration = Some(Duration::from_millis(60));
            owned.acknowledged = owned.revision;
        }
        let poll = state
            .audio_playback
            .poll(AudioPlaybackMode::Preroll, audio_anchor(1_920))
            .expect("actual exact output acknowledgement");
        let mut events = poll.events.into_iter().filter(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeReprepareOutputQuiesced { .. }
            )
        });
        let event = events.next().expect("Media publishes quiesced final callback evidence");
        assert!(
            events.next().is_none(),
            "one exact acknowledgement produces one final event"
        );
        event
    }

    #[test]
    fn native_reprepare_actual_app_quiesced_final_callback_refines_phase_without_resuming() {
        let (mut state, output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual required");
        let captured_at = handled_at + Duration::from_millis(10);
        let event = native_hold_actual_quiesced(&mut state, &output, captured_at, 2_880);
        assert!(
            matches!(&event, AudioPlaybackEvent::NativeReprepareOutputQuiesced {
            final_output: Some(output), final_media_anchor: Some(anchor), ..
        } if output.active_callback_consumed_frames == 2_880 && !output.active && *anchor == audio_anchor(0))
        );
        state
            .handle_audio_playback_event(event, captured_at)
            .expect("final actual acknowledgement");
        let epoch = state.playback_engine.snapshot().epoch;
        let now = state.playback_engine.monotonic_high_water();
        assert_eq!(
            state
                .playback_engine
                .authoritative_audio_sample_position_at(
                    epoch,
                    now,
                    AudioSampleRate::new(48_000).expect("rate")
                )
                .expect("final exact phase")
                .sample(),
            2_400
        );
        assert!(
            state.playback_engine.next_wake(now).expect("hold wake").is_none(),
            "acknowledged output must stop 2ms retirement polls"
        );
        assert_eq!(
            state.audio_playback.snapshot(AudioPlaybackMode::Preroll).state,
            mondrian_media::AudioPlaybackState::RepreparePending
        );
        assert_eq!(output.lock().queued, 0);
        native_hold_assert_frozen(&mut state);
    }

    #[test]
    fn native_reprepare_actual_app_quiesced_unrepresentable_counter_finishes_polling_at_accepted_phase(
    ) {
        let (mut state, output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual required");
        let captured_at = handled_at + Duration::from_millis(10);
        let event = native_hold_actual_quiesced(&mut state, &output, captured_at, u64::MAX);
        // The Media event and App conversion are real. The SDK/device fact is
        // representable as u64 but cannot become a canonical signed sample.
        let observation = state
            .native_pending_clock_observation(
                Some(output.lock().snapshot),
                Some(audio_anchor(0)),
                true,
            )
            .expect("App evidence conversion succeeds")
            .expect("running callback proof");
        assert!(observation.consumed_frames > i64::MAX as u64);
        state
            .handle_audio_playback_event(event, captured_at)
            .expect("actual ack must finalize even when sample arithmetic rejects evidence");
        let epoch = state.playback_engine.snapshot().epoch;
        let now = state.playback_engine.monotonic_high_water();
        assert_eq!(
            state
                .playback_engine
                .authoritative_audio_sample_position_at(
                    epoch,
                    now,
                    AudioSampleRate::new(48_000).expect("rate")
                )
                .expect("accepted phase")
                .sample(),
            1_920
        );
        assert!(
            state.playback_engine.next_wake(now).expect("hold wake").is_none(),
            "malformed final evidence must not leave perpetual 2ms polling"
        );
        assert_eq!(
            state.audio_playback.snapshot(AudioPlaybackMode::Preroll).state,
            mondrian_media::AudioPlaybackState::RepreparePending
        );
        native_hold_assert_frozen(&mut state);
    }

    #[test]
    fn native_reprepare_actual_app_old_quiesced_event_cannot_finalize_new_generation() {
        let (mut state, output, required, handled_at) =
            native_hold_actual_required(true, false, false);
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("actual required");
        let captured_at = handled_at + Duration::from_millis(10);
        let old_event = native_hold_actual_quiesced(&mut state, &output, captured_at, 2_880);
        state
            .audio_playback
            .reprime(audio_anchor(17_000))
            .expect("rotate actual pending generation");
        let before = state.playback_engine.snapshot();
        let ticket = state.playback_engine.native_audio_control_hold_ticket();
        state
            .handle_audio_playback_event(old_event, captured_at)
            .expect("old final event is rejected");
        assert_eq!(state.playback_engine.snapshot(), before);
        assert_eq!(
            state.playback_engine.native_audio_control_hold_ticket(),
            ticket
        );
        assert!(state
            .playback_engine
            .next_wake(state.playback_engine.monotonic_high_water())
            .expect("still unfinalized")
            .is_some());
    }
}

fn native_audio_diagnostic_message(
    record: &mondrian_core::NativeAudioDiagnosticRecord,
    source: mondrian_core::NativeAudioDiagnosticSource,
) -> Option<(AppMessage, notifications::AppNotificationSeverity)> {
    use mondrian_core::NativeAudioDiagnosticSeverity as Native;
    use notifications::AppNotificationSeverity as Product;
    let (key, urgency) = match record.severity() {
        Native::Debug | Native::Info => return None,
        Native::Warning => ("notification-native-audio-warning", Product::Warning),
        Native::Error => ("notification-native-audio-error", Product::Error),
        Native::Fatal => ("notification-native-audio-fatal", Product::Error),
        Native::HostMisbehaving => ("notification-native-audio-host-misbehavior", Product::Error),
        Native::PluginMisbehaving => (
            "notification-native-audio-plugin-misbehavior",
            Product::Error,
        ),
        Native::Unknown => (
            "notification-native-audio-unknown-severity",
            Product::Warning,
        ),
    };
    let (encoding, detail) = match std::str::from_utf8(record.bytes()) {
        Ok(text) => ("text", text.to_owned()),
        Err(_) => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut text = String::with_capacity(record.bytes().len() * 2);
            for byte in record.bytes() {
                text.push(char::from(HEX[usize::from(byte >> 4)]));
                text.push(char::from(HEX[usize::from(byte & 15)]));
            }
            ("hex", text)
        }
    };
    let facts = record.facts();
    Some((
        AppMessage::new(key)
            .with_text("detail", detail)
            .with_text("encoding", encoding)
            .with_text("instance", source.instance.to_string())
            .with_number("process", i64::from(source.process_id.get()))
            .with_number("severity", i64::from(record.raw_severity()))
            .with_text("truncated", if facts.truncated { "yes" } else { "no" })
            .with_text("null", if facts.null_message { "yes" } else { "no" }),
        urgency,
    ))
}

impl AppState {
    fn publish_native_audio_diagnostics(
        &mut self,
        batch: mondrian_core::NativeAudioDiagnosticBatch,
    ) {
        use mondrian_core::NativeAudioDiagnosticSeverity as Severity;
        let source = batch.source();
        // Presentation identity is never a native owner lookup or author lease.
        // Sequence is deliberately absent so identical repeated reports dedupe.
        let operation = format!(
            "native-audio:{}:{}:{}:{}:{}:{:?}:{:?}:{}",
            source.root_plan,
            source.root_session,
            source.local_plan,
            source.local_session,
            source.instance,
            source.location,
            source.insertion,
            source.process_id
        );
        for record in batch.records() {
            match record.severity() {
                Severity::Debug => {
                    tracing::debug!(?source, sequence=record.sequence(), severity=record.raw_severity(), facts=?record.facts(), bytes=?record.bytes(), "native audio diagnostic")
                }
                Severity::Info => {
                    tracing::info!(?source, sequence=record.sequence(), severity=record.raw_severity(), facts=?record.facts(), bytes=?record.bytes(), "native audio diagnostic")
                }
                Severity::Warning | Severity::Unknown => {
                    tracing::warn!(?source, sequence=record.sequence(), severity=record.raw_severity(), facts=?record.facts(), bytes=?record.bytes(), "native audio diagnostic")
                }
                Severity::Error
                | Severity::Fatal
                | Severity::HostMisbehaving
                | Severity::PluginMisbehaving => {
                    tracing::error!(?source, sequence=record.sequence(), severity=record.raw_severity(), facts=?record.facts(), bytes=?record.bytes(), "native audio diagnostic")
                }
            }
            if let Some((message, severity)) = native_audio_diagnostic_message(record, source) {
                self.set_status_hint(
                    message.clone(),
                    severity == notifications::AppNotificationSeverity::Error,
                );
                self.notifications.publish(operation.clone(), severity, message);
            }
        }
        if batch.loss().incomplete() {
            tracing::warn!(?source, loss=?batch.loss(), "native audio diagnostic prefix is incomplete");
            let message = AppMessage::new("notification-native-audio-log-incomplete")
                .with_text("instance", source.instance.to_string())
                .with_number("process", i64::from(source.process_id.get()))
                .with_text("capacity", if batch.loss().capacity { "yes" } else { "no" })
                .with_text(
                    "contention",
                    if batch.loss().contention { "yes" } else { "no" },
                )
                .with_text(
                    "exhausted",
                    if batch.loss().sequence_exhausted {
                        "yes"
                    } else {
                        "no"
                    },
                );
            self.set_status_hint(message.clone(), false);
            self.notifications.publish(
                format!("{operation}:incomplete"),
                notifications::AppNotificationSeverity::Warning,
                message,
            );
        }
    }
}

#[cfg(test)]
mod native_diagnostic_product_contracts {
    use super::*;
    use mondrian_core::*;
    fn source() -> NativeAudioDiagnosticSource {
        NativeAudioDiagnosticSource {
            root_plan: AudioPreparedPlanId::new(),
            root_session: AudioRenderSessionId::new(),
            local_plan: AudioPreparedPlanId::new(),
            local_session: AudioRenderSessionId::new(),
            instance: AudioProcessorInstanceId::new(),
            location: NativeAudioDiagnosticLocation::Output(ProgramOutputId::new()),
            insertion: NativeAudioDiagnosticInsertion::PreFader,
            process_id: std::num::NonZeroU32::new(789).expect("owned projection control"),
        }
    }
    #[test]
    fn native_diagnostic_product_seven_levels_keep_low_priority_out_of_toasts_and_fatal_does_not_mutate_transport(
    ) {
        let source = source();
        let mut batch =
            NativeAudioDiagnosticBatch::new(source, NativeAudioDiagnosticLoss::default());
        for (index, severity) in [
            NativeAudioDiagnosticSeverity::Debug,
            NativeAudioDiagnosticSeverity::Info,
            NativeAudioDiagnosticSeverity::Warning,
            NativeAudioDiagnosticSeverity::Error,
            NativeAudioDiagnosticSeverity::Fatal,
            NativeAudioDiagnosticSeverity::HostMisbehaving,
            NativeAudioDiagnosticSeverity::PluginMisbehaving,
        ]
        .into_iter()
        .enumerate()
        {
            batch
                .push(
                    NativeAudioDiagnosticRecord::project(
                        index as u64,
                        index as i32,
                        severity,
                        NativeAudioDiagnosticMessageFacts::default(),
                        b"owned native message",
                    )
                    .expect("bounded prefix"),
                )
                .expect("bounded batch");
        }
        let mut app = AppState::new();
        let playing = app.is_playing();
        app.publish_native_audio_diagnostics(batch);
        let observed: Vec<_> =
            app.notifications.iter().map(|notification| notification.message.id).collect();
        assert_eq!(
            observed,
            [
                "notification-native-audio-warning",
                "notification-native-audio-error",
                "notification-native-audio-fatal",
                "notification-native-audio-host-misbehavior",
                "notification-native-audio-plugin-misbehavior"
            ]
        );
        assert_eq!(
            app.is_playing(),
            playing,
            "native severity is not a lifecycle/transport command"
        );
    }
    #[test]
    fn native_diagnostic_product_invalid_utf8_unknown_severity_and_sticky_loss_are_explicit_and_repeated_tail_dedupes(
    ) {
        let source = source();
        let record = NativeAudioDiagnosticRecord::project(
            17,
            -17,
            NativeAudioDiagnosticSeverity::Unknown,
            NativeAudioDiagnosticMessageFacts { invalid_utf8: true, ..Default::default() },
            &[0xff, 0x00, 0x7f],
        )
        .expect("retained original bytes");
        let (message, urgency) =
            native_audio_diagnostic_message(&record, source).expect("unknown retained as warning");
        assert_eq!(urgency, notifications::AppNotificationSeverity::Warning);
        assert_eq!(message.id, "notification-native-audio-unknown-severity");
        assert_eq!(
            message.args.get("encoding"),
            Some(&AppMessageValue::Text("hex".to_owned()))
        );
        assert_eq!(
            message.args.get("detail"),
            Some(&AppMessageValue::Text("ff007f".to_owned()))
        );
        assert_eq!(
            message.args.get("severity"),
            Some(&AppMessageValue::Number(-17))
        );
        let mut app = AppState::new();
        let mut first =
            NativeAudioDiagnosticBatch::new(source, NativeAudioDiagnosticLoss::default());
        first.push(record).expect("one record");
        app.publish_native_audio_diagnostics(first.clone());
        app.publish_native_audio_diagnostics(first);
        assert_eq!(
            app.notifications.iter().count(),
            1,
            "same report is not repeated toast spam"
        );
        let lost = NativeAudioDiagnosticBatch::new(
            source,
            NativeAudioDiagnosticLoss {
                capacity: true,
                contention: true,
                sequence_exhausted: false,
            },
        );
        app.publish_native_audio_diagnostics(lost.clone());
        app.publish_native_audio_diagnostics(lost);
        assert_eq!(
            app.notifications.iter().count(),
            2,
            "sticky loss remains observable without repeated tail spam"
        );
        assert_eq!(
            app.notifications.iter().last().expect("loss fact").message.id,
            "notification-native-audio-log-incomplete"
        );
    }
}

impl AppState {
    fn observe_native_author_state_entry_retirement(
        &mut self,
        pending_generation: u64,
        final_output: Option<mondrian_media::RealtimeAudioOutputSnapshot>,
        final_media_anchor: Option<AudioSamplePosition>,
        quiesced: bool,
        handled_at: Instant,
    ) -> mondrian_core::Result<()> {
        if self.audio_playback.native_control_hold_generation() != Some(pending_generation) {
            return Ok(());
        }
        let now = self
            .playback_timestamp_for_observation(handled_at)
            .map(|time| time.max(self.playback_engine.monotonic_high_water()))
            .map_err(|error| transport_action_error("native_author_state_entry_hold", error))?;
        if self.is_playing() {
            // A deliberate transport action retires the old ticket. Its newer
            // phase must not be overwritten by historical retiring-output data.
            let previous = self
                .playback_engine
                .native_audio_control_hold_ticket()
                .filter(|ticket| ticket.pending_generation() == pending_generation);
            let observation = if !quiesced || previous.is_some() {
                match self.native_pending_clock_observation(
                    final_output,
                    final_media_anchor,
                    quiesced,
                ) {
                    Ok(observation) => observation,
                    Err(error) => {
                        tracing::warn!(%error,"native state-entry output observation rejected; retaining the accepted transport phase");
                        None
                    }
                }
            } else {
                None
            };
            let ticket = match self.playback_engine.hold_for_native_audio_control(
                pending_generation,
                observation,
                now,
            ) {
                Ok(ticket) => ticket,
                Err(error) => {
                    tracing::warn!(%error,"native state-entry provisional hold observation rejected");
                    self.playback_engine
                        .hold_for_native_audio_control(pending_generation, None, now)
                        .map_err(|error| {
                            transport_action_error("native_author_state_entry_hold", error)
                        })?
                }
            };
            if quiesced {
                let finalized = match self.playback_engine.finalize_native_audio_control_hold(
                    ticket,
                    observation,
                    now,
                ) {
                    Ok(finalized) => finalized,
                    Err(error) => {
                        tracing::warn!(%error,"native state-entry final output observation rejected");
                        false
                    }
                };
                if !finalized {
                    self.playback_engine
                        .finalize_native_audio_control_hold(ticket, None, now)
                        .map_err(|error| {
                            transport_action_error("native_author_state_entry_anchor", error)
                        })?;
                }
            }
        }
        if quiesced {
            let anchor = self.authoritative_audio_anchor(
                &self.playback_engine,
                now,
                "native_author_state_entry_anchor",
            )?;
            self.audio_playback
                .finalize_native_control_anchor(pending_generation, anchor)
                .map_err(|error| {
                    transport_action_error("native_author_state_entry_anchor", error)
                })?;
        }
        Ok(())
    }

    fn advance_native_reprepare_product(&mut self, generation: u64) -> mondrian_core::Result<()> {
        let AppAudioPlayback::Available(playback) = &self.audio_playback else {
            return Ok(());
        };
        if !playback.native_reprepare_can_prepare(generation) {
            return Ok(());
        }
        let renderer = self
            .native_audio_renderer
            .as_ref()
            .filter(|weak| {
                let identity: std::sync::Weak<dyn AudioPcmRenderer> = (*weak).clone();
                self.audio_playback.matches_source_weak(&identity)
            })
            .and_then(std::sync::Weak::upgrade);
        let Some(renderer) = renderer else {
            return Ok(());
        };
        let attachment = playback.native_reprepare_editor_target();
        if !self.settle_native_editor_for_reprepare(attachment)? {
            return Ok(());
        }
        if let AppAudioPlayback::Available(playback) = &mut self.audio_playback
            && playback
                .request_native_reprepare(generation, renderer.native_reprepare_request())
                .map_err(|error| transport_action_error("native_audio_reprepare", error))?
        {
            self.invalidate_native_audio_parameter_presentation();
        }
        Ok(())
    }

    fn finish_native_reprepare_product(
        &mut self,
        pending_generation: u64,
        handled_at: Instant,
    ) -> mondrian_core::Result<()> {
        if self.audio_playback.native_reprepare_pending_generation() != Some(pending_generation)
            || !self.is_playing()
        {
            // Resource settlement may finish while paused. Keep this exact
            // Source/HOLD; only a later explicit transport entry admits PCM.
            return Ok(());
        }
        let now = self
            .playback_timestamp_for_observation(handled_at)
            .map(|time| time.max(self.playback_engine.monotonic_high_water()))
            .map_err(|error| transport_action_error("native_audio_reprepare_entry", error))?;
        let mut engine = self.playback_engine.clone();
        if let Some(ticket) = engine.native_audio_control_hold_ticket()
            && ticket.pending_generation() == pending_generation
        {
            let binding = self
                .playback_timeline_binding(self.last_content_frame()?)
                .map_err(|error| transport_action_error("native_audio_reprepare_entry", error))?;
            engine
                .finish_native_audio_control_hold_reprime(ticket, binding, now)
                .map_err(|error| transport_action_error("native_audio_reprepare_entry", error))?;
        }
        let anchor =
            self.authoritative_audio_anchor(&engine, now, "native_audio_reprepare_entry")?;
        if self
            .audio_playback
            .finish_native_reprepare(pending_generation, anchor)
            .map_err(|error| transport_action_error("native_audio_reprepare_entry", error))?
        {
            self.playback_engine = engine;
            if let (Some(source), Some(session), Some(sequence)) = (
                self.native_audio_renderer
                    .as_ref()
                    .filter(|weak| {
                        let identity: std::sync::Weak<dyn AudioPcmRenderer> = (*weak).clone();
                        self.audio_playback.matches_source_weak(&identity)
                    })
                    .and_then(std::sync::Weak::upgrade),
                self.authoring_session_id(),
                self.active_sequence().map(|sequence| sequence.id),
            ) {
                self.audio_monitoring.bind_meter(
                    session,
                    sequence,
                    source.meter_observer(),
                    source.delivery_evidence(),
                );
            }
            self.capture_playback_evidence();
        }
        Ok(())
    }

    fn finish_native_author_state_entry_product(
        &mut self,
        pending_generation: u64,
        target: mondrian_core::NativeAudioEditorTarget,
        handled_at: Instant,
    ) -> mondrian_core::Result<()> {
        if self.audio_playback.native_control_hold_generation() != Some(pending_generation) {
            return Ok(());
        }
        let now = self
            .playback_timestamp_for_observation(handled_at)
            .map(|time| time.max(self.playback_engine.monotonic_high_water()))
            .map_err(|error| transport_action_error("native_author_state_entry_reprime", error))?;
        let mut engine = self.playback_engine.clone();
        if let Some(ticket) = engine.native_audio_control_hold_ticket()
            && ticket.pending_generation() == pending_generation
        {
            let binding =
                self.playback_timeline_binding(self.last_content_frame()?).map_err(|error| {
                    transport_action_error("native_author_state_entry_reprime", error)
                })?;
            engine.finish_native_audio_control_hold_reprime(ticket, binding, now).map_err(
                |error| transport_action_error("native_author_state_entry_reprime", error),
            )?;
        }
        let anchor =
            self.authoritative_audio_anchor(&engine, now, "native_author_state_entry_reprime")?;
        if self
            .audio_playback
            .finish_native_author_state_entry(target, anchor)
            .map_err(|error| transport_action_error("native_author_state_entry_reprime", error))?
        {
            self.playback_engine = engine;
            // Metadata observation has no DSP/native lock. The real installed
            // source is already validated by Media's target/claim admission.
            if let (Some(source), Some(session), Some(sequence)) = (
                self.native_audio_renderer.as_ref().and_then(std::sync::Weak::upgrade),
                self.authoring_session_id(),
                self.active_sequence().map(|sequence| sequence.id),
            ) {
                self.audio_monitoring.bind_meter(
                    session,
                    sequence,
                    source.meter_observer(),
                    source.delivery_evidence(),
                );
            }
            self.capture_playback_evidence();
        }
        Ok(())
    }
}
