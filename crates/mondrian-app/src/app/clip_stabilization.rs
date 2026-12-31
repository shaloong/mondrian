//! Stabilizer-specific capture and verification on the shared Clip worker.
use super::{
    clip_analysis::{failure, AnalysisInput, ClipAnalysisStatus, Kind, Target},
    AppState,
};
use mondrian_core::{mask_data::MaskTrackingSettings, ClipId, EffectId, Result};
use mondrian_effects::stabilization::{StabilizationMethod, StabilizationRecord};
use mondrian_renderer::stabilization::{stabilization_analysis_for_clip, ClipStabilizationCapture};

use mondrian_effects::tracking::trajectories::MAX_TRACK_FRAMES;

impl AnalysisInput<'_> {
    pub(super) fn stabilization_capture(&self) -> Result<ClipStabilizationCapture> {
        ClipStabilizationCapture::new(
            self.clip,
            self.media_input(),
            self.frame_rate,
            MaskTrackingSettings::default(),
            StabilizationMethod::from_effect(self.effect).map_err(failure)?,
            MAX_TRACK_FRAMES,
        )
        .map_err(failure)
    }

    pub(super) fn validate_stabilization(&self, record: &StabilizationRecord) -> Result<()> {
        if record.method() != StabilizationMethod::from_effect(self.effect).map_err(failure)? {
            return Err(failure(
                "stabilization method changed while analyzing the clip",
            ));
        }
        mondrian_renderer::stabilization::validate_stabilization_input(record, &self.media_input())
            .map_err(failure)?;
        stabilization_analysis_for_clip(
            record,
            self.clip,
            self.media.source,
            MaskTrackingSettings::default(),
            self.frame_rate,
        )
        .map_err(failure)?;
        Ok(())
    }
}

fn target(clip: ClipId, effect: EffectId) -> Target {
    Target { clip, effect, kind: Kind::Stabilization }
}

impl AppState {
    pub(crate) fn can_analyze_clip_stabilization(&self) -> bool {
        self.can_start_clip_analysis()
    }

    pub(crate) fn clip_stabilization_status(
        &self,
        clip: ClipId,
        effect: EffectId,
        has_analysis: bool,
    ) -> ClipAnalysisStatus {
        self.clip_analysis_status(target(clip, effect), has_analysis)
    }

    pub(super) fn start_clip_stabilization(
        &mut self,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<()> {
        self.start_clip_analysis(target(clip, effect))
    }

    pub(super) fn cancel_clip_stabilization(
        &mut self,
        clip: ClipId,
        effect: EffectId,
    ) -> Result<()> {
        self.cancel_clip_analysis(target(clip, effect))
    }
}
