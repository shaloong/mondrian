use super::{
    AnalysisEvidence, AnalysisMediaInput, AnalysisRecord, MotionAnalysis, MotionPayload,
    TrackingError,
};
use mondrian_core::{ResolvedPictureGeometry, SourceSampleTarget, TimelineTime};
use mondrian_effects::tracking::trajectories::PointTracks;

/// A motion job needs the placement's source interpretation in addition to
/// media and decode identity. The measured raster can be smaller or non-square.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipAnalysisInput {
    /// Stream and working-space decisions.
    pub media: AnalysisMediaInput,
    /// Encoded extent, aspect, scan and orientation before downsampling.
    pub picture: ResolvedPictureGeometry,
}

/// Select the input evidence required by a particular measurement family.
pub trait CapturePayload: MotionPayload {
    /// Resolved inputs frozen by the host at dispatch.
    type Input: std::fmt::Debug;
    /// Shared media and decoder contract.
    fn media(input: &Self::Input) -> &AnalysisMediaInput;
    /// Placement geometry supplied at capture, if the algorithm uses it.
    fn picture(input: &Self::Input) -> Option<ResolvedPictureGeometry>;
    /// Frozen input obligations independent of frame-local rendering.
    fn evidence(record: &AnalysisRecord<Self>) -> AnalysisEvidence;
    /// Seal the measured payload with its typed interpretation.
    fn seal(
        input: &Self::Input,
        identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: Self,
    ) -> Result<AnalysisRecord<Self>, TrackingError>;
}

impl CapturePayload for PointTracks {
    type Input = AnalysisMediaInput;
    fn media(input: &Self::Input) -> &AnalysisMediaInput {
        input
    }
    // Point coordinates are defined directly on the encoded raster. Display
    // geometry enters at transfer time and is absent from the original wire.
    fn picture(_: &Self::Input) -> Option<ResolvedPictureGeometry> {
        None
    }

    fn evidence(record: &AnalysisRecord<Self>) -> AnalysisEvidence {
        AnalysisEvidence::new(record, None, None)
    }
    fn seal(
        input: &Self::Input,
        identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: Self,
    ) -> Result<AnalysisRecord<Self>, TrackingError> {
        AnalysisRecord::<Self>::new(input.source, identity, end, targets, tracks)
    }
}

impl CapturePayload for MotionAnalysis {
    type Input = ClipAnalysisInput;
    fn media(input: &Self::Input) -> &AnalysisMediaInput {
        &input.media
    }
    fn picture(input: &Self::Input) -> Option<ResolvedPictureGeometry> {
        Some(input.picture)
    }

    fn evidence(record: &AnalysisRecord<Self>) -> AnalysisEvidence {
        let space = match record.tracks() {
            MotionAnalysis::Reframe(path) => Some(path.working_space()),
            MotionAnalysis::Camera(path) => Some(path.working_space()),
            _ => None,
        };
        AnalysisEvidence::new(record, Some(record.picture()), space)
    }
    fn seal(
        input: &Self::Input,
        identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: Self,
    ) -> Result<AnalysisRecord<Self>, TrackingError> {
        AnalysisRecord::<Self>::new(
            input.media.source,
            identity,
            end,
            targets,
            tracks,
            input.picture,
        )
    }
}
