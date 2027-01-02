//! Resolve the concrete analysis from the current effect. Commands carry
//! stable identities only, never serialized requests or evidence.
use super::{
    failure, AnalysisInput, AppState, BakedMesh, ClipAnalysisCapture, ClipAnalysisRecord,
    ClipAnalysisStatus, ClipId, EffectId, EffectNode, EffectType, Kind, Result, Target,
};
use mondrian_effects::tracking::motion::MotionRequest;
use mondrian_renderer::clip_motion::ClipAnalysisInput;

impl Kind {
    pub(super) fn motion(effect: &EffectType) -> Option<Self> {
        match effect {
            EffectType::PlanarTracker => Some(Self::Planar),
            EffectType::RollingShutterRepair => Some(Self::Rolling),
            EffectType::SphericalStabilizer => Some(Self::Spherical),
            EffectType::CameraTracker => Some(Self::Camera),
            EffectType::AutoReframe => Some(Self::Reframe),
            _ => None,
        }
    }
}

impl AnalysisInput<'_> {
    pub(super) fn motion_capture(&self) -> Result<ClipAnalysisCapture> {
        let request = MotionRequest::from_effect(self.effect).map_err(failure)?;
        let input = ClipAnalysisInput {
            media: self.media_input(),
            picture: self.media.picture.map_err(failure)?,
        };
        ClipAnalysisCapture::new(self.clip, self.frame_rate, input, request).map_err(failure)
    }
}

impl AppState {
    fn motion_target(&self, clip: ClipId, effect: EffectId) -> Option<Target> {
        let source = self.active_sequence()?.find_clip(clip)?;
        let node = source.effects.iter().find(|e| e.id == effect)?;
        let kind = Kind::motion(&node.effect_type)?;
        Some(Target { clip, effect, kind })
    }

    /// Lightweight projection only. Publishing and baking verify the full record.
    pub(crate) fn motion_analysis_status(
        &self,
        clip: ClipId,
        effect: &EffectNode,
    ) -> Option<ClipAnalysisStatus> {
        let kind = Kind::motion(&effect.effect_type)?;
        Some(self.clip_analysis_status(
            Target { clip, effect: effect.id, kind },
            ClipAnalysisRecord::has_record(effect),
        ))
    }

    pub(crate) fn can_analyze_motion(&self, clip: ClipId, effect: EffectId) -> bool {
        self.can_start_clip_analysis()
            && self.active_sequence().is_some_and(|sequence| {
                sequence
                    .clip_track_location(clip)
                    .is_some_and(|location| location.is_video_track && !location.is_locked)
                    && sequence.find_clip(clip).is_some_and(|source| {
                        source.media_asset_id().is_some()
                            && source.effects.iter().any(|node| {
                                node.id == effect
                                    && Kind::motion(&node.effect_type).is_some()
                                    && !BakedMesh::is_baked(node)
                            })
                    })
            })
    }

    pub(crate) fn can_cancel_motion(&self, clip: ClipId, effect: EffectId) -> bool {
        self.motion_target(clip, effect).is_some_and(|target| {
            matches!(
                self.clip_analysis_status(target, false),
                ClipAnalysisStatus::Analyzing { .. }
            )
        })
    }

    pub(in crate::app) fn start_motion_analysis(
        &mut self,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<()> {
        let target = self
            .motion_target(clip, effect)
            .ok_or_else(|| failure("motion analysis effect not found"))?;
        self.start_clip_analysis(target)
    }

    pub(in crate::app) fn cancel_motion_analysis(
        &mut self,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<()> {
        let target = self
            .motion_target(clip, effect)
            .ok_or_else(|| failure("motion analysis effect not found"))?;
        self.cancel_clip_analysis(target)
    }
}
