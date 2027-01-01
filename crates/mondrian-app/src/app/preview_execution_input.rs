//! App composition adapter for immutable production Preview input.

use std::time::Instant;

use crate::app::preview_media_source::PreviewProxyGenerationIntent;
use crate::app::preview_runtime::{
    PreviewAuthoringSnapshot, PreviewExecutionSnapshot, PreviewFrameDemandSnapshot,
    PreviewFrameExecutionRequest, PreviewProxyDemandSink, PreviewProxySelectionSnapshot,
    PreviewTransportSnapshot, PreviewVideoPrerollRequest,
};
use crate::app::proxy_generation::{ProxyGenerationOrigin, ProxyGenerationRequestOutcome};
use crate::app::AppState;

impl AppState {
    /// Capture one borrowed, immutable and internally coherent Preview input.
    pub(crate) fn preview_execution_snapshot(
        &self,
        sampled_at: Instant,
    ) -> PreviewExecutionSnapshot<'_> {
        let source = self.source_monitor();
        let engine = &self.playback_engine;
        let authoring =
            self.authoring
                .as_ref()
                .filter(|_| self.source_transport_available())
                .map(|session| {
                    let document = session.document();
                    PreviewAuthoringSnapshot::new(
                        session.session_id(),
                        session.author_generation().get(),
                        self.media_asset_mutations.last_committed_relink,
                        source.map_or(&document.sequences, |source| &source.sequences),
                        &document.color_environment,
                        session.asset_library().as_ref(),
                        PreviewProxySelectionSnapshot::new(
                            &document.settings,
                            &document.proxy_mode_assets,
                            self.proxy_config(),
                        ),
                    )
                });
        let playback = engine.snapshot();
        let demand = engine.pending_frame_demand().map(|demand| {
            PreviewFrameDemandSnapshot::new(demand, self.playback_frame_deadline_at(sampled_at))
        });
        let transport = PreviewTransportSnapshot::new(
            playback.state,
            playback.position,
            playback.rate,
            playback.epoch,
            playback.quality_revision,
            self.playback_preview_resolution_scale(),
            self.last_timeline_seek_source,
            demand,
        )
        .with_frame_loop(engine.frame_loop())
        .with_frame_period(engine.frame_period().ok())
        .with_priming_work_deadline(self.playback_priming_work_deadline_at(sampled_at));
        PreviewExecutionSnapshot::new(authoring, transport, &self.viewer_display_management)
    }

    /// Capture a frame-producing request with the App's narrow Proxy command Adapter.
    pub(crate) fn preview_frame_execution_request(
        &self,
        sampled_at: Instant,
    ) -> PreviewFrameExecutionRequest<'_> {
        PreviewFrameExecutionRequest::new(self.preview_execution_snapshot(sampled_at), self)
    }

    /// Capture ticketless preparation for the exact immediate playback successor.
    pub(crate) fn preview_successor_execution_request(
        &self,
        sampled_at: Instant,
    ) -> Option<PreviewFrameExecutionRequest<'_>> {
        let projected = self
            .playback_timestamp_for_observation(sampled_at)
            .and_then(|now| self.playback_engine.projected_synthetic_frame_at(now))
            .ok()
            .flatten();
        PreviewFrameExecutionRequest::successor(
            self.preview_execution_snapshot(sampled_at),
            self,
            projected,
        )
    }

    /// Capture ticketless CPU preparation for a bounded future playback frame.
    pub(crate) fn preview_lookahead_execution_request(
        &self,
        sampled_at: Instant,
        offset: usize,
    ) -> Option<PreviewFrameExecutionRequest<'_>> {
        PreviewFrameExecutionRequest::lookahead(
            self.preview_execution_snapshot(sampled_at),
            self,
            offset,
        )
    }

    /// Capture ticketless CPU/GPU preparation for an exact farther playback
    /// coordinate returned by the cold-activation planner.
    #[cfg_attr(not(any(test, feature = "validation")), allow(dead_code))]
    pub(crate) fn preview_cold_activation_execution_request(
        &self,
        sampled_at: Instant,
        frame: i64,
    ) -> Option<PreviewFrameExecutionRequest<'_>> {
        PreviewFrameExecutionRequest::lookahead_frame(
            self.preview_execution_snapshot(sampled_at),
            self,
            frame,
        )
    }

    /// Recapture preroll facts after terminal Frame Deliveries were applied.
    pub(crate) fn preview_video_preroll_request(
        &self,
        sampled_at: Instant,
    ) -> PreviewVideoPrerollRequest<'_> {
        PreviewVideoPrerollRequest::new(
            self.preview_execution_snapshot(sampled_at),
            self.playback_engine.frame_demand().map(|demand| demand.identity()),
            self,
        )
    }
}

impl PreviewProxyDemandSink for AppState {
    fn request_preview_proxy(
        &self,
        intent: PreviewProxyGenerationIntent,
    ) -> ProxyGenerationRequestOutcome {
        let outcome = self.proxy_generation.request_observed_source(
            intent.asset_id,
            intent.source,
            intent.config,
            intent.color,
            ProxyGenerationOrigin::PlaybackRecovery,
        );
        self.refresh_proxy_resource_decision_after_request(&outcome);
        outcome
    }
}
