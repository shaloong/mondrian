//! Exact media capture for autonomous point tracking. Frame requests are frozen
//! before dispatch. Only fully checked observations can be replayed or published.

use crate::{
    media_analysis::{analysis_request, frame_requests, FrameRequest, GridError},
    prepare_decoded_cpu_source_frame, DecodedCpuSourceFrame, RenderCpuColorExecutionSession,
    RenderInputTransform, SourceFramePreparationIntent,
};
use mondrian_core::{
    timeline_data::AlphaInterpretation, ColorEngine, ExecutionCancellationToken, ImageSampling,
    MediaFileFingerprint, Rational, SourceSampleTarget, TimelineTime, WorkingColorSpace,
};
use mondrian_effects::tracking::{
    trajectories::{PointTracks, TrackRequest, MAX_TRACK_FRAMES},
    AnalysisSource, PointTrackingFrame, TrackingError,
};
use mondrian_media::{
    PreviewDecodeOutcome, PreviewDecodeSessionContext, PreviewSourceColorContract,
};
use mondrian_timeline::Clip;
use serde::{Deserialize, Serialize};
use std::path::Path;

const REVISION: u32 = 1;
const MAX_ANALYSIS_DIMENSION: u32 = 2048;

/// Failures never publish a partially measured or stale track.
#[derive(Debug, thiserror::Error)]
pub enum PointCaptureError {
    /// Clip timing and retiming must resolve to an exact analysis grid.
    #[error("invalid point tracking schedule: {0}")]
    Schedule(String),
    /// The media, its interpretation or its sample grid has changed.
    #[error("point tracking source or sample mapping changed")]
    Stale,
    /// Serialized record cannot be replayed by this implementation.
    #[error("inconsistent or unsupported point tracking record")]
    InvalidRecord,
    /// Includes cooperative cancellation and feature selection errors.
    #[error(transparent)]
    Tracking(#[from] TrackingError),
    /// A frame could not be converted into the requested analysis space.
    #[error("point tracking input at {time}: {reason}")]
    Input {
        /// Clip-local sample time.
        time: TimelineTime,
        /// Decoder or color transform detail.
        reason: String,
    },
}
impl From<GridError> for PointCaptureError {
    fn from(error: GridError) -> Self {
        Self::Schedule(error.to_string())
    }
}

/// Source identity including the exact decoding and color conversion decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointTrackingInput {
    /// Asset, stream and original file revision.
    pub source: AnalysisSource,
    /// Input range and matrix authority for the decoder.
    pub color: PreviewSourceColorContract,
    /// Alpha policy of the source placement.
    pub alpha: AlphaInterpretation,
    /// Color engine used at the CPU working-space boundary.
    pub engine: ColorEngine,
    /// This space also determines luminance coefficients for matching.
    pub working_space: WorkingColorSpace,
    /// Whether the source should be tone mapped before matching.
    pub tone_map: bool,
}

impl PointTrackingInput {
    fn intent(&self) -> SourceFramePreparationIntent {
        if self.color.is_data_texture() {
            SourceFramePreparationIntent::data_texture(self.working_space)
        } else {
            RenderInputTransform::to_working(self.working_space, self.tone_map, self.engine.clone())
                .into()
        }
    }
}

/// Frozen sample identity separate from the borrowed decoder and its caches.
#[derive(Debug)]
pub struct PointCapture {
    input: PointTrackingInput,
    request: TrackRequest,
    frames: Vec<FrameRequest>,
    end: TimelineTime,
}

impl PointCapture {
    /// Freeze exact interpreted media requests on the sequence clock.
    pub fn new(
        clip: &Clip,
        rate: Rational,
        input: PointTrackingInput,
        request: TrackRequest,
    ) -> Result<Self, PointCaptureError> {
        if clip.media_asset_id() != Some(input.source.asset)
            || !input.source.media.authorizes_reuse()
        {
            return Err(PointCaptureError::Stale);
        }
        let frames = frame_requests(clip, rate, MAX_TRACK_FRAMES)?;
        request.validate(frames.len())?;
        let end = clip.clip_time_out().map_err(GridError::Clip)?;
        Ok(Self { input, request, frames, end })
    }

    /// Total observations including the reference frame and any off-grid in point.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Walk outwards from the reference, converting every decoded frame through
    /// the production CPU input stage. File replacement invalidates the whole run.
    pub fn analyze_media(
        &self,
        path: &Path,
        decoder: &mut PreviewDecodeSessionContext,
        cancellation: &ExecutionCancellationToken,
        progress: impl FnMut(usize, usize),
    ) -> Result<PointTrackRecord, PointCaptureError> {
        let validate = || {
            if cancellation.is_canceled() {
                return Err(PointCaptureError::Tracking(TrackingError::Canceled));
            }
            if MediaFileFingerprint::capture(path) != self.input.source.media {
                return Err(PointCaptureError::Stale);
            }
            Ok(())
        };
        validate()?;
        let times: Vec<_> = self.frames.iter().map(|frame| frame.time).collect();
        let mut session = RenderCpuColorExecutionSession::default();
        let intent = self.input.intent();
        let tracks = PointTracks::analyze::<PointCaptureError>(
            self.request.clone(),
            &times,
            |index| {
                let FrameRequest { time, source } = self.frames[index];
                let request = analysis_request(
                    path,
                    self.input.source,
                    source,
                    self.input.color,
                    Some(MAX_ANALYSIS_DIMENSION),
                );
                let fail = |reason| PointCaptureError::Input { time, reason };
                let canceled = cancellation.clone();
                let decoded: DecodedCpuSourceFrame = match decoder
                    .decode_cancellable(request, move || canceled.is_canceled())
                    .map_err(|e| fail(e.to_string()))?
                {
                    PreviewDecodeOutcome::Frame(frame) => frame.into(),
                    PreviewDecodeOutcome::FloatFrame(frame) => frame.into(),
                    PreviewDecodeOutcome::Unorm16Frame(frame) => frame.into(),
                    PreviewDecodeOutcome::Canceled(_) => return Err(TrackingError::Canceled.into()),
                    PreviewDecodeOutcome::CpuYuvFrame(_)
                    | PreviewDecodeOutcome::NativeGpuFrame(_) => {
                        return Err(fail("expected CPU RGBA source samples".to_owned()))
                    }
                };
                if cancellation.is_canceled() {
                    return Err(TrackingError::Canceled.into());
                }
                // Analysis coordinates are normalized on the decoded raster. The
                // consumer supplies display aspect when fitting physical motion.
                let prepared = prepare_decoded_cpu_source_frame(
                    decoded,
                    self.input.alpha,
                    intent.clone(),
                    ImageSampling::UNIT_SQUARE,
                )
                .map_err(|e| fail(e.to_string()))?;
                let frame = prepared
                    .execute_cpu_with_session(&mut session)
                    .map_err(|e| fail(e.to_string()))?
                    .frame
                    .into_rgba_f32();
                Ok(PointTrackingFrame::from_working_frame(frame, || {
                    cancellation.is_canceled()
                })?)
            },
            || cancellation.is_canceled(),
            progress,
        )?;
        validate()?;
        PointTrackRecord::try_from(StoredTracks {
            revision: REVISION,
            input: self.input.clone(),
            end: self.end,
            targets: self.frames.iter().map(|r| r.source).collect(),
            tracks,
        })
    }
}

/// Persisted measurements. Validate against a freshly captured placement before
/// consuming them. Moving a clip without changing any local sample is harmless.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "StoredTracks")]
pub struct PointTrackRecord(StoredTracks);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredTracks {
    revision: u32,
    input: PointTrackingInput,
    end: TimelineTime,
    targets: Box<[SourceSampleTarget]>,
    tracks: PointTracks,
}

impl TryFrom<StoredTracks> for PointTrackRecord {
    type Error = PointCaptureError;
    fn try_from(record: StoredTracks) -> Result<Self, Self::Error> {
        let samples = record.tracks.samples();
        if record.revision != REVISION
            || !record.input.source.media.authorizes_reuse()
            || samples.len() != record.targets.len()
            || samples.last().is_none_or(|last| last.time >= record.end)
            || record.tracks.raster().iter().any(|&dim| dim > MAX_ANALYSIS_DIMENSION)
        {
            return Err(PointCaptureError::InvalidRecord);
        }
        Ok(Self(record))
    }
}

impl PointTrackRecord {
    /// Reject stale jobs, target changes and altered sample boundary policies.
    pub fn validate_for(&self, capture: &PointCapture) -> Result<&PointTracks, PointCaptureError> {
        let record = &self.0;
        if record.input != capture.input
            || record.tracks.request() != &capture.request
            || record.end != capture.end
            || record.targets.len() != capture.frames.len()
            || capture.frames.iter().zip(&record.targets).zip(record.tracks.samples()).any(
                |((request, &target), sample)| {
                    request.source != target || request.time != sample.time
                },
            )
        {
            return Err(PointCaptureError::Stale);
        }
        Ok(&record.tracks)
    }
}

#[cfg(test)]
mod tests;
