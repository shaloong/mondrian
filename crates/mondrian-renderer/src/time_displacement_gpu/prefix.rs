use crate::{PreparedClipEffectInputSample, PreparedVisualProgram};
use mondrian_core::{timeline_data::TimelineClipExecutionRef, MondrianError, Rational, Result};
use mondrian_effects::{time_displacement::DisplacementSample, CompiledEffectStageBinding};

impl PreparedVisualProgram {
    /// Only a frozen group's exact time may be used. A missing picture, stale
    /// owner or a boundary-adjusted address cannot validate a different group.
    pub fn prepare_displacement_sample(
        &self,
        placement: TimelineClipExecutionRef,
        stage: &CompiledEffectStageBinding,
        sample: &DisplacementSample,
        grid: Rational,
    ) -> Result<PreparedClipEffectInputSample> {
        let invalid = || MondrianError::EffectGraphEvaluationFailed {
            reason: "time displacement requires an exact, available clip-stage input".to_owned(),
        };
        if placement.clip_time != sample.owner_time() {
            return Err(invalid());
        }
        self.prepare_clip_effect_input_sample(placement, stage, sample.retime(), grid)?
            .filter(|prepared| prepared.sample().placement().clip_time == sample.time())
            .ok_or_else(invalid)
    }
}
