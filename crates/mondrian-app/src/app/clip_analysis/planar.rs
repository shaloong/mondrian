//! Bake a verified source observation as an independent destination effect.
use super::{failure, AppState, Kind, Target};
use crate::app::{
    planar_transfer::{can_transfer, plan_transfer, TransferRequest},
    AppMessage,
};
use mondrian_core::{ClipId, EffectId, MediaFileFingerprint, Result};
use mondrian_effects::{
    tracking::{baked_mesh::BakedMesh, motion::MotionAnalysis, planar::PlanarMode},
    EffectType,
};
use mondrian_renderer::clip_motion::ClipAnalysisRecord;

impl AppState {
    /// Lightweight structural hint. Avoid reading files or materializing saved
    /// measurements for each potential destination on every Inspector paint.
    pub(crate) fn can_bake_planar_track(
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
                                && node.effect_type == EffectType::PlanarTracker
                                && !BakedMesh::is_baked(node)
                                && ClipAnalysisRecord::has_record(node)
                        })
                    })
            })
    }

    pub(in crate::app) fn bake_planar_track(
        &mut self,
        clip: ClipId,
        effect: EffectId,
        destination: ClipId,
    ) -> Result<bool> {
        if !self.can_start_clip_analysis() {
            return Err(failure(
                "Stop playback or wait for clip analysis before baking",
            ));
        }
        let sequence = self.active_sequence().ok_or_else(|| failure("No active sequence"))?;
        if !can_transfer(sequence, clip, destination) {
            return Err(failure(
                "Select an overlapping, unlocked destination video clip",
            ));
        }
        let input =
            self.analysis_input(sequence, Target { clip, effect, kind: Kind::Planar }, false)?;
        if BakedMesh::is_baked(input.effect) {
            return Err(failure("A baked mesh is not a source analysis"));
        }
        let record = ClipAnalysisRecord::from_effect(input.effect)
            .map_err(failure)?
            .ok_or_else(|| failure("Analyze the source surface before baking"))?;
        let MotionAnalysis::Planar(tracks) =
            record.validate_for(&input.motion_capture()?).map_err(failure)?
        else {
            return Err(failure("Expected a planar analysis"));
        };
        input.verify_file()?;
        let target = sequence
            .find_clip(destination)
            .ok_or_else(|| failure("Destination clip no longer exists"))?;
        let media = self.tracking_media_source(target, &input.color).map_err(failure)?;
        let kind = match tracks.request().mode {
            PlanarMode::Mesh => EffectType::PlanarTracker,
            PlanarMode::Point | PlanarMode::Plane => EffectType::CornerPin,
        };

        let node = self.instantiate_effect_for_active_sequence(kind, "planar_track_transfer")?;
        let mut plan = plan_transfer(
            sequence,
            TransferRequest {
                source: clip,
                target: destination,
                source_picture: record.picture(),
                target_picture: media.picture.map_err(failure)?,
                tracks,
                tracker: input.effect,
            },
            node,
        )?;
        self.resolve_effect_resources(&mut plan.effect)?;
        // The planner can process thousands of samples. Recheck both files
        // immediately before the one undoable edit.
        input.verify_file()?;
        if MediaFileFingerprint::capture(&media.path) != media.source.media {
            return Err(failure(
                "Destination media changed while computing the surface",
            ));
        }
        self.commit_active_sequence_edit(
            format!("烘焙平面跟踪（{} 个采样）", plan.count),
            move |sequence| {
                if !can_transfer(sequence, clip, destination) {
                    return Err(failure("Destination clip is no longer writable"));
                }
                let target = sequence
                    .find_clip_mut(destination)
                    .ok_or_else(|| failure("Missing destination clip"))?;
                // Pin before all existing effects so its basis remains the target's
                // encoded media grid. No other author property or input is edited.
                target.insert_effect_node_at(0, plan.effect);
                Ok(())
            },
        )?;
        self.set_status_hint(
            AppMessage::new("status-planar-track-baked")
                .with_count("count", plan.count)
                .with_text("track", plan.label),
            false,
        );
        Ok(true)
    }
}
