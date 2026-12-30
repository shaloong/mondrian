//! Exact media capture for autonomous point tracking. Frame requests are frozen
//! before dispatch. Only fully checked observations can be replayed or published.

use crate::{
    media_analysis::{analysis_request, frame_requests, FrameRequest, GridError},
    prepare_decoded_cpu_source_frame, DecodedCpuSourceFrame, RenderCpuColorExecutionSession,
    RenderInputTransform, SourceFramePreparationIntent,
};
use mondrian_core::{
    timeline_data::AlphaInterpretation, ColorEngine, ExecutionCancellationToken, ImageSampling,
    MediaFileFingerprint, Rational, TimelineTime, WorkingColorSpace,
};
use mondrian_effects::tracking::{
    trajectories::{
        effect_tracks, PointTrackAnalysis, PointTracks, TrackRequest, MAX_TRACK_FRAMES,
        MAX_TRACK_RASTER_DIMENSION,
    },
    AnalysisSource, PointTrackingFrame, TrackingError,
};
use mondrian_effects::EffectNode;
use mondrian_media::{
    PreviewDecodeOutcome, PreviewDecodeSessionContext, PreviewSourceColorContract,
};
use mondrian_timeline::Clip;
use serde::{Deserialize, Serialize};
use std::path::Path;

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
    // Persist the result of the decoder/color decision, without exposing its
    // implementation types or storing a second copy of project configuration.
    fn identity(&self) -> Result<[u8; 32], PointCaptureError> {
        let bytes = serde_json::to_vec(self).map_err(|_| PointCaptureError::InvalidRecord)?;
        Ok(blake3::derive_key(
            "mondrian.point-tracking.input.v1",
            &bytes,
        ))
    }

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
                    Some(MAX_TRACK_RASTER_DIMENSION),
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
        Ok(PointTrackRecord(PointTrackAnalysis::new(
            self.input.source,
            self.input.identity()?,
            self.end,
            self.frames.iter().map(|r| r.source).collect(),
            tracks,
        )?))
    }
}

/// Portable analysis paired with renderer-side replay verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PointTrackRecord(PointTrackAnalysis);

impl PointTrackRecord {
    /// Inspector hint only. Replay and transfer require full verification.
    pub fn has_record(effect: &EffectNode) -> bool {
        PointTrackAnalysis::has_current_record(effect)
    }

    /// Recover the current analysis. Missing and superseded records are inert.
    pub fn from_effect(effect: &EffectNode) -> Result<Option<Self>, PointCaptureError> {
        Ok(effect_tracks(effect)?.map(Self))
    }

    /// Publish completed measurements if controls still match.
    pub fn store_in_effect(&self, effect: &mut EffectNode) -> Result<(), PointCaptureError> {
        self.0.store_in_effect(effect).map_err(Into::into)
    }

    /// Verify the media, decoder interpretation, controls and sample grid.
    pub fn validate_for(&self, capture: &PointCapture) -> Result<&PointTracks, PointCaptureError> {
        if self.0.source() != capture.input.source
            || self.0.input_identity() != capture.input.identity()?
        {
            return Err(PointCaptureError::Stale);
        }
        self.check_grid(&capture.request, capture.end, &capture.frames)
    }

    /// Verify the clip-local schedule for prepared replay. Publication and
    /// transfer additionally require full input evidence via [Self::validate_for].
    pub fn validate_clip(
        &self,
        clip: &Clip,
        rate: Rational,
        request: &TrackRequest,
    ) -> Result<&PointTracks, PointCaptureError> {
        if clip.media_asset_id() != Some(self.0.source().asset) {
            return Err(PointCaptureError::Stale);
        }
        let end = clip.clip_time_out().map_err(GridError::Clip)?;
        let frames = frame_requests(clip, rate, MAX_TRACK_FRAMES)?;
        self.check_grid(request, end, &frames)
    }

    fn check_grid(
        &self,
        request: &TrackRequest,
        end: TimelineTime,
        frames: &[FrameRequest],
    ) -> Result<&PointTracks, PointCaptureError> {
        let tracks = self.0.tracks();
        if tracks.request() != request
            || self.0.end() != end
            || self.0.targets().len() != frames.len()
            || frames
                .iter()
                .zip(self.0.targets())
                .zip(tracks.samples())
                .any(|((frame, target), row)| frame.time != row.time || frame.source != *target)
        {
            return Err(PointCaptureError::Stale);
        }
        Ok(tracks)
    }
}

#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod tests;
