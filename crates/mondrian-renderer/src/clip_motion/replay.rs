//! Bind offline measurements to the original picture before choosing a
//! proxy, cached frame or native working representation. A single placement
//! has one interpretation even when several measured effects consume it.
use super::{
    AnalysisMediaInput, AnalysisRecord, AnalysisSource, ClipAnalysisError, ClipAnalysisInput,
    MotionPayload, WorkingColorSpace,
};
use mondrian_core::{timeline_data::AlphaInterpretation, ResolvedPictureGeometry};
use mondrian_media::PreviewSourceColorContract;
use mondrian_timeline::sequence::MediaInputColorContext;

impl ClipAnalysisInput {
    /// Rebuild the same semantic media input for capture and playback. CPU/GPU
    /// transport, proxy files, sampled extents and decode limits are not inputs.
    pub fn resolved(
        source: AnalysisSource,
        color: PreviewSourceColorContract,
        alpha: AlphaInterpretation,
        context: &MediaInputColorContext,
        picture: ResolvedPictureGeometry,
    ) -> Self {
        Self {
            media: AnalysisMediaInput {
                source,
                color,
                alpha,
                engine: context.engine.clone(),
                working_space: context.working_color_space,
                tone_map: context.input_tone_map,
            },
            picture,
        }
    }
}

/// One clip's compact replay contract. Kept outside the pixel graph because a
/// measured camera can be at rest for a frame, or have an identity crop.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnalysisEvidence {
    source: AnalysisSource,
    input_identity: [u8; 32],
    // Point measurements are in encoded-axis UV. Their v2 wire intentionally
    // does not freeze an orientation or pixel aspect ratio.
    picture: Option<ResolvedPictureGeometry>,
    // Reframe also persists the measurement space on its trajectory.
    working_space: Option<WorkingColorSpace>,
}

impl AnalysisEvidence {
    pub(crate) fn stabilization(
        record: &mondrian_effects::stabilization::StabilizationRecord,
    ) -> Self {
        Self {
            source: record.source(),
            input_identity: record.input_identity(),
            picture: None,
            working_space: None,
        }
    }
    pub(super) fn new<T: MotionPayload>(
        record: &AnalysisRecord<T>,
        picture: Option<ResolvedPictureGeometry>,
        working_space: Option<WorkingColorSpace>,
    ) -> Self {
        Self {
            source: record.source(),
            input_identity: record.input_identity(),
            picture,
            working_space,
        }
    }

    /// Validate against the original stream, never a substitute proxy stream.
    pub fn validate(&self, input: &ClipAnalysisInput) -> Result<(), ClipAnalysisError> {
        self.check_input(&input.media, Some(input.picture))
    }

    pub(super) fn check_input(
        &self,
        input: &AnalysisMediaInput,
        picture: Option<ResolvedPictureGeometry>,
    ) -> Result<(), ClipAnalysisError> {
        if input.source != self.source
            || self.input_identity != input.identity()?
            || self.working_space.is_some_and(|space| space != input.working_space)
            || self.picture.is_some() && self.picture != picture
        {
            return Err(ClipAnalysisError::Stale);
        }
        Ok(())
    }

    /// Different current records must agree before this placement can run.
    pub(crate) fn merge(slot: &mut Option<Self>, next: Self) -> Result<(), ClipAnalysisError> {
        if let Some(current) = slot {
            if current.source != next.source
                || current.input_identity != next.input_identity
                || matches!((current.working_space,next.working_space), (Some(a), Some(b)) if a != b)
                || matches!((current.picture,next.picture), (Some(a), Some(b)) if a != b)
            {
                return Err(ClipAnalysisError::Stale);
            }
            current.working_space = current.working_space.or(next.working_space);
            current.picture = current.picture.or(next.picture);
        } else {
            *slot = Some(next);
        }
        Ok(())
    }
}
