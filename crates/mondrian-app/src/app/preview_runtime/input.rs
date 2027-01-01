//! Immutable input contract for one production Preview execution turn.
//!
//! The values in this module borrow canonical authoring state only for the
//! duration of one call. They are not retained by the Runtime and never become
//! a second authoring or Playback authority.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use mondrian_assets::AssetLibrary;
use mondrian_core::types::AssetId;
use mondrian_core::{
    DisplayManagementPolicy, FramePosition, ProjectColorEnvironment, ProjectSettings,
};
use mondrian_editor_state::AuthoringSessionId;
use mondrian_media::{PreviewPlaybackDirection, ProxyConfig};
use mondrian_playback::{
    FrameDemand, FrameDemandIdentity, FramePresentationQuality, FramePresentationTicket,
    PlaybackEpoch, PlaybackRate, PreviewResolutionScale, TransportState,
};
use mondrian_renderer::PreparedVisualAuthorSnapshotIdentity;
use mondrian_timeline::sequence::{Sequence, SequenceCollection};

use crate::app::playback_preview::PreviewTransportIntent;
use crate::app::preview_execution::PreviewPlaybackIntent;
use crate::app::preview_media_source::PreviewProxyGenerationIntent;
use crate::app::proxy_generation::ProxyGenerationRequestOutcome;
use crate::app::ui_actions::TimelineSeekSource;

/// Scheduling role of one frame-producing Preview request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewFrameExecutionPurpose {
    /// Resolve the exact visible transport frame and carry its Frame Demand.
    Current,
    /// Prepare the immediate successor without presentation authority.
    SuccessorPreparation { defer_cpu: bool },
    /// Prepare CPU-side work for a farther bounded playback lookahead.
    ///
    /// This purpose cannot mutate the immediate-successor publication slot.
    /// A Presentation Adapter may retain the resulting ticketless frame only
    /// until that exact coordinate becomes the immediate successor.
    LookaheadPreparation,
    /// Prepare backend objects for one farther cold source activation without
    /// retaining its frame evaluation in the ordinary four-entry LRU.
    #[cfg_attr(not(any(test, feature = "validation")), allow(dead_code))]
    ColdActivationPreparation,
}

/// Narrow command seam used when Preview source resolution discovers missing
/// or stale proxy work.
///
/// The immutable execution snapshot never contains this command authority.
pub(crate) trait PreviewProxyDemandSink {
    /// Submit one exact proxy demand to its domain-owned execution module.
    fn request_preview_proxy(
        &self,
        intent: PreviewProxyGenerationIntent,
    ) -> ProxyGenerationRequestOutcome;
}

/// Project proxy-selection facts captured for one Preview execution turn.
pub(crate) struct PreviewProxySelectionSnapshot<'a> {
    enabled: bool,
    forced_assets: &'a BTreeSet<AssetId>,
    config: ProxyConfig,
}

impl<'a> PreviewProxySelectionSnapshot<'a> {
    /// Capture the exact Project proxy policy used by this turn.
    pub(crate) fn new(
        settings: &ProjectSettings,
        forced_assets: &'a BTreeSet<AssetId>,
        config: ProxyConfig,
    ) -> Self {
        Self {
            enabled: settings.proxy_enabled,
            forced_assets,
            config,
        }
    }

    /// Whether this Asset is authored to prefer a proxy.
    pub(crate) fn prefers_proxy(&self, asset_id: AssetId) -> bool {
        self.enabled && self.forced_assets.contains(&asset_id)
    }

    /// Concrete proxy artifact configuration resolved by the App composition root.
    pub(crate) fn config(&self) -> &ProxyConfig {
        &self.config
    }
}

/// Borrowed, internally coherent authoring graph required by Preview.
pub(crate) struct PreviewAuthoringSnapshot<'a> {
    session_id: AuthoringSessionId,
    author_generation: u64,
    last_committed_relink: Option<u64>,
    sequences: &'a SequenceCollection,
    color_environment: &'a ProjectColorEnvironment,
    asset_library: &'a AssetLibrary,
    proxy: PreviewProxySelectionSnapshot<'a>,
}

impl<'a> PreviewAuthoringSnapshot<'a> {
    /// Capture one validated open Authoring Session.
    pub(crate) fn new(
        session_id: AuthoringSessionId,
        author_generation: u64,
        last_committed_relink: Option<u64>,
        sequences: &'a SequenceCollection,
        color_environment: &'a ProjectColorEnvironment,
        asset_library: &'a AssetLibrary,
        proxy: PreviewProxySelectionSnapshot<'a>,
    ) -> Self {
        Self {
            session_id,
            author_generation,
            last_committed_relink,
            sequences,
            color_environment,
            asset_library,
            proxy,
        }
    }

    /// Process-local identity of the exact open Authoring Session.
    pub(crate) const fn session_id(&self) -> AuthoringSessionId {
        self.session_id
    }

    /// Current Project author generation.
    pub(crate) const fn author_generation(&self) -> u64 {
        self.author_generation
    }

    /// Renderer binding identity for this validated immutable author snapshot.
    ///
    /// Preview rotates its Program cache whenever `session_id` changes, so the
    /// monotonic generation is unique within the active cache scope.
    pub(crate) const fn visual_author_snapshot_identity(
        &self,
    ) -> PreparedVisualAuthorSnapshotIdentity {
        PreparedVisualAuthorSnapshotIdentity::new(self.author_generation)
    }

    /// Canonical active Sequence.
    pub(crate) fn active_sequence(&self) -> Option<&Sequence> {
        self.sequences.active()
    }

    /// Complete canonical Sequence graph supplied to renderer closure preparation.
    pub(crate) fn sequences(&self) -> &[Sequence] {
        self.sequences.sequences.as_slice()
    }

    /// Project-owned color engine shared by every Sequence.
    pub(crate) const fn color_environment(&self) -> &ProjectColorEnvironment {
        self.color_environment
    }

    /// Exact open Project Asset Library.
    pub(crate) const fn asset_library(&self) -> &AssetLibrary {
        self.asset_library
    }

    /// Captured Project proxy-selection policy.
    pub(crate) const fn proxy(&self) -> &PreviewProxySelectionSnapshot<'a> {
        &self.proxy
    }

    /// Last content frame in the active Sequence.
    pub(crate) fn last_content_frame(&self) -> Option<i64> {
        self.active_sequence()?.last_content_frame().ok()
    }
}

/// One current Frame Demand captured together with its Adapter-domain deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreviewFrameDemandSnapshot {
    demand: FrameDemand,
    adapter_deadline: Option<Instant>,
}

impl PreviewFrameDemandSnapshot {
    /// Bind one authoritative demand to the deadline projected at capture time.
    pub(crate) const fn new(demand: FrameDemand, adapter_deadline: Option<Instant>) -> Self {
        Self { demand, adapter_deadline }
    }

    /// Opaque identity carried by Preview worker work.
    pub(crate) const fn identity(self) -> FrameDemandIdentity {
        self.demand.identity()
    }

    /// Adapter-domain deadline lowered exactly once for this turn.
    pub(crate) const fn adapter_deadline(self) -> Option<Instant> {
        self.adapter_deadline
    }

    /// Derive both limits from the same clock projection. An unbounded
    /// demand or a policy without grace needs no separate start check.
    pub(super) fn start_deadline(self) -> Option<Instant> {
        let grace = self.demand.late_presentation_grace_ns;
        if grace == 0 {
            return None;
        }
        self.adapter_deadline?.checked_sub(std::time::Duration::from_nanos(grace))
    }

    /// Create presentation authority without rereading Playback state.
    pub(crate) const fn presentation_ticket(
        self,
        quality: FramePresentationQuality,
    ) -> FramePresentationTicket {
        FramePresentationTicket::for_demand(self.demand, quality)
    }
}

/// Coherent Playback facts sampled once for one Preview execution turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreviewTransportSnapshot {
    state: TransportState,
    position: FramePosition,
    rate: PlaybackRate,
    epoch: PlaybackEpoch,
    quality_revision: u64,
    runtime_scale: PreviewResolutionScale,
    seek_source: TimelineSeekSource,
    demand: Option<PreviewFrameDemandSnapshot>,
    priming_work_deadline: Option<Instant>,
    frame_period: Option<Duration>,
    frame_loop: Option<mondrian_playback::PlaybackFrameLoop>,
    purpose: PreviewFrameExecutionPurpose,
}

impl PreviewTransportSnapshot {
    /// Capture the exact transport facts consumed by Preview.
    pub(crate) const fn new(
        state: TransportState,
        position: FramePosition,
        rate: PlaybackRate,
        epoch: PlaybackEpoch,
        quality_revision: u64,
        runtime_scale: PreviewResolutionScale,
        seek_source: TimelineSeekSource,
        demand: Option<PreviewFrameDemandSnapshot>,
    ) -> Self {
        Self {
            state,
            position,
            rate,
            epoch,
            quality_revision,
            runtime_scale,
            seek_source,
            demand,
            priming_work_deadline: None,
            frame_period: None,
            frame_loop: None,
            purpose: PreviewFrameExecutionPurpose::Current,
        }
    }

    /// Exact current frame sampled from the Playback Engine.
    pub(crate) const fn current_frame(self) -> i64 {
        self.position.frame
    }

    /// Exact adjacent Timeline frame in the active playback direction.
    pub(crate) fn adjacent_playback_frame(self) -> Option<i64> {
        self.playback_frame_at_offset(1)
    }

    /// Exact bounded future Timeline frame in the active playback direction.
    pub(crate) fn playback_frame_at_offset(self, offset: usize) -> Option<i64> {
        self.playback_frame_at_offset_from(self.position.frame, offset)
    }

    pub(super) fn playback_frame_at_offset_from(self, frame: i64, offset: usize) -> Option<i64> {
        if let Some(range) = self.frame_loop {
            return range.frame_at_offset(frame, offset);
        }
        let offset = i64::try_from(offset).ok()?;
        if self.rate.is_forward() {
            frame.checked_add(offset)
        } else {
            frame.checked_sub(offset)
        }
    }

    pub(crate) const fn with_frame_loop(
        mut self,
        frame_loop: Option<mondrian_playback::PlaybackFrameLoop>,
    ) -> Self {
        self.frame_loop = frame_loop;
        self
    }

    /// Media-session traversal direction without exposing Playback rate math.
    pub(crate) const fn playback_direction(self) -> PreviewPlaybackDirection {
        if self.rate.is_forward() {
            PreviewPlaybackDirection::Forward
        } else {
            PreviewPlaybackDirection::Reverse
        }
    }

    /// Whether the Playback decoder family is authoritative.
    pub(crate) const fn is_playing(self) -> bool {
        matches!(
            self.state,
            TransportState::Priming
                | TransportState::Playing
                | TransportState::Recovering
                | TransportState::HoldingForNativeAudioControl
        )
    }

    fn forward_without_loop(self) -> bool {
        self.rate == PlaybackRate::FORWARD_1X && self.frame_loop.is_none()
    }

    pub(super) fn priming_forward(self) -> bool {
        self.is_priming() && self.forward_without_loop()
    }

    pub(super) fn recovering_forward(self) -> bool {
        matches!(self.state, TransportState::Recovering) && self.forward_without_loop()
    }

    pub(super) fn steady_frame_period(self) -> Option<Duration> {
        if matches!(self.state, TransportState::Playing) && self.forward_without_loop() {
            self.frame_period
        } else {
            None
        }
    }

    /// Whether the Engine reached the authored terminal coordinate naturally.
    pub(crate) const fn is_ended(self) -> bool {
        matches!(self.state, TransportState::Ended)
    }

    /// Whether startup preroll currently holds the Clock Master.
    pub(crate) const fn is_priming(self) -> bool {
        matches!(self.state, TransportState::Priming)
    }

    /// Playback Session identity.
    pub(crate) const fn epoch(self) -> PlaybackEpoch {
        self.epoch
    }

    /// Runtime period projected by the Playback Engine, never an Adapter clock.
    pub(crate) const fn frame_period(self) -> Option<Duration> {
        self.frame_period
    }

    pub(crate) const fn with_frame_period(mut self, period: Option<Duration>) -> Self {
        self.frame_period = period;
        self
    }

    /// Exact playback coordinate used to bind prepared Viewer work.
    pub(crate) const fn playback_intent(self) -> PreviewPlaybackIntent {
        PreviewPlaybackIntent::new(self.epoch, self.quality_revision, self.position.frame)
    }

    /// Runtime-only resolution scale after Playback and resource policy merge.
    pub(crate) const fn runtime_scale(self) -> PreviewResolutionScale {
        self.runtime_scale
    }

    /// Most recent user seek interaction class.
    pub(crate) const fn seek_source(self) -> TimelineSeekSource {
        self.seek_source
    }

    /// Minimal transport identity consumed by Preview execution.
    pub(crate) const fn intent(self) -> PreviewTransportIntent {
        PreviewTransportIntent::new(self.is_playing(), self.is_priming(), self.epoch)
    }

    /// Current Frame Demand, if any.
    pub(crate) const fn demand(self) -> Option<PreviewFrameDemandSnapshot> {
        self.demand
    }

    /// Bind a read-only work horizon; this never creates presentation authority.
    pub(crate) const fn with_priming_work_deadline(mut self, deadline: Option<Instant>) -> Self {
        self.priming_work_deadline = deadline;
        self
    }

    /// Original active Priming horizon, including after current presentation.
    pub(crate) const fn priming_work_deadline(self) -> Option<Instant> {
        self.priming_work_deadline
    }

    /// Whether optional media may start without preempting the initial picture.
    /// A consumed ticket is necessary but is never itself a media Ready proof.
    pub(crate) fn allows_future_media_admission(self, observed_at: Instant) -> bool {
        !self.is_priming()
            || (self.demand.is_none()
                && self.priming_work_deadline.is_some_and(|deadline| observed_at < deadline))
    }

    /// Whether this snapshot describes bounded immediate-successor preparation.
    pub(crate) const fn is_successor_preparation(self) -> bool {
        matches!(
            self.purpose,
            PreviewFrameExecutionPurpose::SuccessorPreparation { .. }
        )
    }

    /// Keep the intent available for cache and in-flight reconciliation
    /// even when starting new CPU work would compete with current playback.
    pub(super) const fn should_defer_successor_cpu_work(self) -> bool {
        matches!(
            self.purpose,
            PreviewFrameExecutionPurpose::SuccessorPreparation { defer_cpu: true }
        )
    }

    /// Whether this snapshot is ticketless bounded playback preparation.
    pub(crate) const fn is_speculative_preparation(self) -> bool {
        matches!(
            self.purpose,
            PreviewFrameExecutionPurpose::SuccessorPreparation { .. }
                | PreviewFrameExecutionPurpose::LookaheadPreparation
                | PreviewFrameExecutionPurpose::ColdActivationPreparation
        )
    }

    /// Whether this snapshot may only warm CPU-side work for a farther frame.
    pub(crate) const fn is_lookahead_preparation(self) -> bool {
        matches!(
            self.purpose,
            PreviewFrameExecutionPurpose::LookaheadPreparation
                | PreviewFrameExecutionPurpose::ColdActivationPreparation
        )
    }

    /// Whether this request is the ephemeral farther cold-source prewarm.
    pub(crate) const fn is_cold_activation_preparation(self) -> bool {
        matches!(
            self.purpose,
            PreviewFrameExecutionPurpose::ColdActivationPreparation
        )
    }

    fn for_successor_preparation(mut self, projected: Option<i64>) -> Option<Self> {
        if !self.is_playing() {
            return None;
        }
        let frame = self.adjacent_playback_frame()?;
        // Sample before removing the ticket. A pending current picture may
        // still be waiting for media before it can claim the sole CPU slot.
        // At the successor boundary the preparation itself is useful again.
        let defer_cpu = match projected {
            Some(at) if at == frame => false,
            Some(at) if at == self.position.frame => self.demand.is_some(),
            Some(_) => true,
            None => false,
        };
        self.position = FramePosition::new(frame, self.position.time_base);
        self.demand = None;
        self.purpose = PreviewFrameExecutionPurpose::SuccessorPreparation { defer_cpu };
        Some(self)
    }

    fn for_lookahead_preparation(mut self, offset: usize) -> Option<Self> {
        if !self.is_playing() || offset < 2 {
            return None;
        }
        let frame = self.playback_frame_at_offset(offset)?;
        self.position = FramePosition::new(frame, self.position.time_base);
        self.demand = None;
        self.purpose = PreviewFrameExecutionPurpose::LookaheadPreparation;
        Some(self)
    }
}

/// Borrowed immutable input for one production Preview execution turn.
pub(crate) struct PreviewExecutionSnapshot<'a> {
    authoring: Option<PreviewAuthoringSnapshot<'a>>,
    transport: PreviewTransportSnapshot,
    protect_cpu_lookahead: bool,
    viewer_display: &'a DisplayManagementPolicy,
}

impl<'a> PreviewExecutionSnapshot<'a> {
    /// Capture the minimal authoring, transport, and Viewer policy facts.
    pub(crate) const fn new(
        authoring: Option<PreviewAuthoringSnapshot<'a>>,
        transport: PreviewTransportSnapshot,
        viewer_display: &'a DisplayManagementPolicy,
    ) -> Self {
        Self {
            authoring,
            transport,
            viewer_display,
            protect_cpu_lookahead: false,
        }
    }

    pub(super) const fn protects_cpu_lookahead(&self) -> bool {
        self.protect_cpu_lookahead
    }

    /// Open Project authoring view, if a Project is active.
    pub(crate) const fn authoring(&self) -> Option<&PreviewAuthoringSnapshot<'a>> {
        self.authoring.as_ref()
    }

    /// Process-local open-session identity used to scope prepared execution.
    pub(crate) fn authoring_session_id(&self) -> Option<AuthoringSessionId> {
        self.authoring().map(PreviewAuthoringSnapshot::session_id)
    }

    /// Last successful media replacement observed by this open authoring session.
    pub(super) fn last_committed_relink(&self) -> Option<u64> {
        self.authoring().and_then(|author| author.last_committed_relink)
    }

    /// Coherently sampled Playback facts.
    pub(crate) const fn transport(&self) -> PreviewTransportSnapshot {
        self.transport
    }

    /// Machine-local Viewer display policy.
    pub(crate) const fn viewer_display(&self) -> &DisplayManagementPolicy {
        self.viewer_display
    }

    /// Presentation authority derived from the already captured Frame Demand.
    pub(crate) fn presentation_ticket(
        &self,
        quality: FramePresentationQuality,
    ) -> Option<FramePresentationTicket> {
        self.transport.demand().map(|demand| demand.presentation_ticket(quality))
    }
}

/// Complete input for a frame-producing Preview execution call.
pub(crate) struct PreviewFrameExecutionRequest<'a> {
    snapshot: PreviewExecutionSnapshot<'a>,
    proxy_demands: &'a dyn PreviewProxyDemandSink,
}

impl<'a> PreviewFrameExecutionRequest<'a> {
    /// Bind an immutable execution snapshot to the only allowed external command seam.
    pub(crate) const fn new(
        snapshot: PreviewExecutionSnapshot<'a>,
        proxy_demands: &'a dyn PreviewProxyDemandSink,
    ) -> Self {
        Self { snapshot, proxy_demands }
    }

    /// Allow a continuously advancing Window clock to keep a bounded CPU
    /// owner. Headless can wait for its current picture and never opts in.
    pub(crate) fn with_advancing_window_clock(mut self) -> Self {
        self.snapshot.protect_cpu_lookahead = true;
        self
    }

    /// Bind the exact immediate successor as speculative, ticketless work.
    pub(crate) fn successor(
        mut snapshot: PreviewExecutionSnapshot<'a>,
        proxy_demands: &'a dyn PreviewProxyDemandSink,
        projected: Option<i64>,
    ) -> Option<Self> {
        snapshot.transport = snapshot.transport.for_successor_preparation(projected)?;
        Some(Self { snapshot, proxy_demands })
    }

    /// Bind bounded ticketless CPU lookahead beyond the immediate successor.
    pub(crate) fn lookahead(
        mut snapshot: PreviewExecutionSnapshot<'a>,
        proxy_demands: &'a dyn PreviewProxyDemandSink,
        offset: usize,
    ) -> Option<Self> {
        snapshot.transport = snapshot.transport.for_lookahead_preparation(offset)?;
        Some(Self { snapshot, proxy_demands })
    }

    /// Bind one exact farther playback coordinate already discovered by the
    /// bounded cold-activation planner.
    #[cfg_attr(not(any(test, feature = "validation")), allow(dead_code))]
    pub(crate) fn lookahead_frame(
        snapshot: PreviewExecutionSnapshot<'a>,
        proxy_demands: &'a dyn PreviewProxyDemandSink,
        frame: i64,
    ) -> Option<Self> {
        let transport = snapshot.transport();
        let offset = if let Some(range) = transport.frame_loop {
            range.offset_to_frame(transport.current_frame(), frame)?
        } else {
            let distance = match transport.playback_direction() {
                PreviewPlaybackDirection::Forward => {
                    frame.checked_sub(transport.current_frame())?
                }
                PreviewPlaybackDirection::Reverse => {
                    transport.current_frame().checked_sub(frame)?
                }
            };
            usize::try_from(distance).ok()?
        };
        let mut request = Self::lookahead(snapshot, proxy_demands, offset)?;
        request.snapshot.transport.purpose =
            PreviewFrameExecutionPurpose::ColdActivationPreparation;
        Some(request)
    }

    /// Immutable execution facts.
    pub(crate) const fn snapshot(&self) -> &PreviewExecutionSnapshot<'a> {
        &self.snapshot
    }

    /// Proxy demand command seam.
    pub(crate) const fn proxy_demands(&self) -> &dyn PreviewProxyDemandSink {
        self.proxy_demands
    }
}

/// Narrow preroll input captured after terminal deliveries have been applied.
pub(crate) struct PreviewVideoPrerollRequest<'a> {
    snapshot: PreviewExecutionSnapshot<'a>,
    demand: Option<FrameDemandIdentity>,
    proxy_demands: &'a dyn PreviewProxyDemandSink,
}

impl<'a> PreviewVideoPrerollRequest<'a> {
    /// Create a preroll observation from a freshly captured execution snapshot.
    pub(crate) const fn new(
        snapshot: PreviewExecutionSnapshot<'a>,
        demand: Option<FrameDemandIdentity>,
        proxy_demands: &'a dyn PreviewProxyDemandSink,
    ) -> Self {
        Self { snapshot, demand, proxy_demands }
    }

    /// Immutable facts available to preroll observation.
    pub(crate) const fn snapshot(&self) -> &PreviewExecutionSnapshot<'a> {
        &self.snapshot
    }

    /// Exact current demand whose future media window is being inspected.
    pub(crate) const fn demand(&self) -> Option<FrameDemandIdentity> {
        self.demand
    }

    /// Proxy demand command seam retained separately from immutable facts.
    pub(crate) const fn proxy_demands(&self) -> &dyn PreviewProxyDemandSink {
        self.proxy_demands
    }
}
