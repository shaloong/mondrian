//! Autonomous point tracking uses the shared clip-local capture and
//! replay contract, preserving the existing point API and project payload.
pub use crate::clip_motion::{
    AnalysisMediaInput as PointTrackingInput, ClipAnalysisError as PointCaptureError,
};
use crate::clip_motion::{Capture, CaptureRecord};
use mondrian_effects::tracking::trajectories::PointTracks;

/// Frozen point analysis job.
pub type PointCapture = Capture<PointTracks>;
/// Checked point observations and original source evidence.
pub type PointTrackRecord = CaptureRecord<PointTracks>;

#[cfg(test)]
use {
    mondrian_core::{
        timeline_data::AlphaInterpretation, ColorEngine, ExecutionCancellationToken,
        MediaFileFingerprint, Rational, TimelineTime, WorkingColorSpace,
    },
    mondrian_effects::tracking::{trajectories::TrackRequest, AnalysisSource},
    mondrian_media::{PreviewDecodeSessionContext, PreviewSourceColorContract},
    mondrian_timeline::Clip,
};

#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod tests;
