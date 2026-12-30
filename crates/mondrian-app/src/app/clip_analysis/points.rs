//! Point measurements and cross-layer transfer share one capture contract.
//! No trajectory or author-supplied coordinates cross the action boundary.

use super::{failure, AnalysisInput, AppState, ClipAnalysisStatus, Kind, Target};
use crate::app::point_track_transfer::{can_transfer, plan_transfer, TransferRequest};
use crate::app::AppMessage;
use mondrian_core::{ClipId, EffectId, Result};
use mondrian_effects::{tracking::trajectories::TrackRequest, EffectType};
use mondrian_renderer::point_tracking::{PointCapture, PointTrackRecord, PointTrackingInput};

impl AnalysisInput<'_> {
    pub(super) fn point_capture(&self) -> Result<PointCapture> {
        let request = TrackRequest::from_effect(self.effect).map_err(failure)?;
        let input = PointTrackingInput {
            source: self.media.source,
            color: self.media.color,
            alpha: self.media.alpha,
            engine: self.color.engine.clone(),
            working_space: self.color.working_color_space,
            tone_map: self.color.input_tone_map,
        };
        PointCapture::new(self.clip, self.frame_rate, input, request).map_err(failure)
    }
}

fn target(clip: ClipId, effect: EffectId) -> Target {
    Target { clip, effect, kind: Kind::Points }
}

impl AppState {
    pub(crate) fn can_analyze_point_tracking(&self) -> bool {
        self.can_start_clip_analysis()
    }

    pub(crate) fn point_tracking_status(
        &self,
        clip: ClipId,
        effect: EffectId,
        has_analysis: bool,
    ) -> ClipAnalysisStatus {
        self.clip_analysis_status(target(clip, effect), has_analysis)
    }

    pub(in crate::app) fn start_point_tracking(
        &mut self,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<()> {
        self.start_clip_analysis(target(clip, effect))
    }

    pub(in crate::app) fn cancel_point_tracking(
        &mut self,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<()> {
        self.cancel_clip_analysis(target(clip, effect))
    }

    /// Structural availability only. Avoid disk I/O, image probing or replay
    /// of all saved samples on the Inspector paint path.
    pub(crate) fn can_bake_point_track(
        &self,
        clip: ClipId,
        effect: EffectId,
        destination: ClipId,
    ) -> bool {
        self.can_start_clip_analysis()
            && self.active_sequence().is_some_and(|sequence| {
                can_transfer(sequence, clip, destination)
                    && sequence.find_clip(clip).is_some_and(|source| {
                        source.effects.iter().any(|node| {
                            node.id == effect
                                && node.effect_type == EffectType::PointTracker
                                && PointTrackRecord::has_record(node)
                        })
                    })
            })
    }

    pub(in crate::app) fn bake_point_track(
        &mut self,
        clip: ClipId,
        effect: EffectId,
        destination: ClipId,
    ) -> Result<()> {
        if !self.can_start_clip_analysis() {
            return Err(failure(
                "stop playback or wait for the current Clip analysis",
            ));
        }
        let sequence = self.active_sequence().ok_or_else(|| failure("no active Sequence"))?;
        // A locked source can supply measurements. Only the destination is
        // mutated; both the planner and the editor enforce its write lock.
        let input = self.analysis_input(sequence, target(clip, effect), false)?;
        let record = PointTrackRecord::from_effect(input.effect)
            .map_err(failure)?
            .ok_or_else(|| failure("analyze the source Clip first"))?;
        let tracks = record.validate_for(&input.point_capture()?).map_err(failure)?;
        input.verify_file()?;
        let smoothing = TrackRequest::smoothing_radius(input.effect).map_err(failure)?;
        let plan = plan_transfer(
            sequence,
            TransferRequest {
                source: clip,
                target: destination,
                tracks,
                source_picture: input.media.picture.map_err(failure)?,
                smoothing,
            },
        )?;
        let track = sequence
            .video_tracks
            .iter()
            .find(|track| track.id == plan.target.track_id)
            .ok_or_else(|| failure("target track no longer exists"))?;
        let label = track
            .clips
            .iter()
            .find(|clip| clip.id == destination)
            .and_then(|clip| clip.label.as_deref())
            .filter(|name| !name.trim().is_empty())
            .map_or_else(|| format!("Clip {destination}"), str::to_owned);
        let track_name = format!("{} · {}", track.name, label);
        // mutate_clip_properties routes the complete candidate through one
        // commit_sequence_edit, so no axis can be published separately.
        let changed = self.mutate_clip_properties(
            plan.target,
            plan.mutations,
            format!("应用点跟踪运动（{} 帧）", plan.sample_count),
        )?;
        if !changed {
            return Err(failure("point tracking produced no transform changes"));
        }
        self.set_status_hint(
            AppMessage::new("status-point-track-baked")
                .with_count("count", plan.sample_count)
                .with_text("track", track_name),
            false,
        );
        Ok(())
    }
}
