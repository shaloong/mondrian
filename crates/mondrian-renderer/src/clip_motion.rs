//! Exact media capture for offline motion analysis. Frame requests are frozen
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
    motion::{AnalysisRecord, MotionAnalysis, MotionPayload},
    trajectories::{MAX_TRACK_FRAMES, MAX_TRACK_RASTER_DIMENSION},
    AnalysisSource, PointTrackingFrame, TrackingError,
};
use mondrian_effects::EffectNode;
use mondrian_media::{
    PreviewDecodeOutcome, PreviewDecodeSessionContext, PreviewSourceColorContract,
};
use mondrian_timeline::Clip;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Frozen job for planar, rolling shutter, or reframing motion.
pub type ClipAnalysisCapture = Capture<MotionAnalysis>;
/// A completed motion job with replay and publication checks.
pub type ClipAnalysisRecord = CaptureRecord<MotionAnalysis>;

/// Failures never publish a partially measured or stale track.
#[derive(Debug, thiserror::Error)]
pub enum ClipAnalysisError {
    /// Clip timing and retiming must resolve to an exact analysis grid.
    #[error("invalid clip analysis schedule: {0}")]
    Schedule(String),
    /// The media, its interpretation or its sample grid has changed.
    #[error("clip analysis source or sample mapping changed")]
    Stale,
    /// Serialized record cannot be replayed by this implementation.
    #[error("inconsistent or unsupported clip analysis record")]
    InvalidRecord,
    /// Includes cooperative cancellation and feature selection errors.
    #[error(transparent)]
    Tracking(#[from] TrackingError),
    /// A frame could not be converted into the requested analysis space.
    #[error("clip analysis input at {time}: {reason}")]
    Input {
        /// Clip-local sample time.
        time: TimelineTime,
        /// Decoder or color transform detail.
        reason: String,
    },
}
impl From<GridError> for ClipAnalysisError {
    fn from(error: GridError) -> Self {
        Self::Schedule(error.to_string())
    }
}

/// Source identity including the exact decoding and color conversion decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisMediaInput {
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

impl AnalysisMediaInput {
    pub(crate) fn decode_working(
        &self,
        request: mondrian_media::PreviewDecodeRequest<'_>,
        time: TimelineTime,
        sampling: ImageSampling,
        decoder: &mut PreviewDecodeSessionContext,
        session: &mut RenderCpuColorExecutionSession,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<crate::CpuColorFrame, ClipAnalysisError> {
        let fail = |reason| ClipAnalysisError::Input { time, reason };
        let canceled = cancellation.clone();
        let decoded: DecodedCpuSourceFrame = match decoder
            .decode_cancellable(request, move || canceled.is_canceled())
            .map_err(|e| fail(e.to_string()))?
        {
            PreviewDecodeOutcome::Frame(frame) => frame.into(),
            PreviewDecodeOutcome::FloatFrame(frame) => frame.into(),
            PreviewDecodeOutcome::Unorm16Frame(frame) => frame.into(),
            PreviewDecodeOutcome::Canceled(_) => return Err(TrackingError::Canceled.into()),
            PreviewDecodeOutcome::CpuYuvFrame(_) | PreviewDecodeOutcome::NativeGpuFrame(_) => {
                return Err(fail("expected CPU RGBA source samples".to_owned()))
            }
        };
        if cancellation.is_canceled() {
            return Err(TrackingError::Canceled.into());
        }
        let prepared =
            prepare_decoded_cpu_source_frame(decoded, self.alpha, self.intent(), sampling)
                .map_err(|e| fail(e.to_string()))?;
        Ok(prepared
            .execute_cpu_with_session(session)
            .map_err(|e| fail(e.to_string()))?
            .frame)
    }

    // Persist the result of the decoder/color decision, without exposing its
    // implementation types or storing a second copy of project configuration.
    // The point-tracking v2 key and serialized fields are a persisted
    // contract. Algorithms are distinguished by their typed request.
    pub(crate) fn identity(&self) -> Result<[u8; 32], ClipAnalysisError> {
        let bytes = serde_json::to_vec(self).map_err(|_| ClipAnalysisError::InvalidRecord)?;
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

mod input;
mod replay;
pub use input::{CapturePayload, ClipAnalysisInput};
pub use replay::AnalysisEvidence;

/// Frozen sample identity separate from the borrowed decoder and its caches.
#[derive(Debug)]
pub struct Capture<T: CapturePayload> {
    input: T::Input,
    request: T::Request,
    frames: Vec<FrameRequest>,
    end: TimelineTime,
}

impl<T: CapturePayload> Capture<T> {
    /// Freeze exact interpreted media requests on the sequence clock.
    pub fn new(
        clip: &Clip,
        rate: Rational,
        input: T::Input,
        request: T::Request,
    ) -> Result<Self, ClipAnalysisError> {
        let media = T::media(&input);
        if clip.media_asset_id() != Some(media.source.asset)
            || !media.source.media.authorizes_reuse()
        {
            return Err(ClipAnalysisError::Stale);
        }
        let frames = frame_requests(clip, rate, MAX_TRACK_FRAMES)?;
        T::validate_request(&request, frames.len())?;
        let end = clip.clip_time_out().map_err(GridError::Clip)?;
        Ok(Self { input, request, frames, end })
    }

    /// Total observations including the reference frame and any off-grid in point.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Controls frozen before capture.
    pub fn request(&self) -> &T::Request {
        &self.request
    }

    /// Exact source boundary policy, including reverse playback.
    pub fn source_target(&self, index: usize) -> Option<mondrian_core::SourceSampleTarget> {
        self.frames.get(index).map(|frame| frame.source)
    }

    /// Follow the algorithm's decode order, converting each image through
    /// the production CPU input stage. File replacement invalidates the whole run.
    pub fn analyze_media(
        &self,
        path: &Path,
        decoder: &mut PreviewDecodeSessionContext,
        cancellation: &ExecutionCancellationToken,
        progress: impl FnMut(usize, usize),
    ) -> Result<CaptureRecord<T>, ClipAnalysisError> {
        let input = T::media(&self.input);
        let validate = || {
            if cancellation.is_canceled() {
                return Err(ClipAnalysisError::Tracking(TrackingError::Canceled));
            }
            if MediaFileFingerprint::capture(path) != input.source.media {
                return Err(ClipAnalysisError::Stale);
            }
            Ok(())
        };
        validate()?;
        let times: Vec<_> = self.frames.iter().map(|frame| frame.time).collect();
        let mut session = RenderCpuColorExecutionSession::default();
        let tracks = T::measure_on_picture::<ClipAnalysisError>(
            self.request.clone(),
            &times,
            T::picture(&self.input),
            |index| {
                let FrameRequest { time, source } = self.frames[index];
                let request = analysis_request(
                    path,
                    input.source,
                    source,
                    input.color,
                    Some(MAX_TRACK_RASTER_DIMENSION),
                );
                let frame = input
                    .decode_working(
                        request,
                        time,
                        ImageSampling::UNIT_SQUARE,
                        decoder,
                        &mut session,
                        cancellation,
                    )?
                    .into_rgba_f32();
                Ok(PointTrackingFrame::from_working_frame(frame, || {
                    cancellation.is_canceled()
                })?)
            },
            || cancellation.is_canceled(),
            progress,
        )?;
        validate()?;
        Ok(CaptureRecord(T::seal(
            &self.input,
            input.identity()?,
            self.end,
            self.frames.iter().map(|r| r.source).collect(),
            tracks,
        )?))
    }
}

/// Portable analysis paired with renderer-side replay verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent, bound(deserialize = "T:CapturePayload"))]
pub struct CaptureRecord<T: CapturePayload>(AnalysisRecord<T>);

impl CaptureRecord<MotionAnalysis> {
    /// The original picture geometry at capture, before analysis scaling.
    pub fn picture(&self) -> mondrian_core::ResolvedPictureGeometry {
        self.0.picture()
    }
}

impl<T: CapturePayload> CaptureRecord<T> {
    /// Inspector hint only. Replay and transfer require full verification.
    pub fn has_record(effect: &EffectNode) -> bool {
        AnalysisRecord::<T>::has_current_record(effect)
    }

    /// Recover the current analysis. Missing and superseded records are inert.
    pub fn from_effect(effect: &EffectNode) -> Result<Option<Self>, ClipAnalysisError> {
        Ok(AnalysisRecord::<T>::from_effect(effect)?.map(Self))
    }

    /// Publish completed measurements if controls still match.
    pub fn store_in_effect(&self, effect: &mut EffectNode) -> Result<(), ClipAnalysisError> {
        self.0.store_in_effect(effect).map_err(Into::into)
    }

    /// Check the resolved stream, media revision and full color decisions.
    pub fn validate_input(&self, input: &T::Input) -> Result<(), ClipAnalysisError> {
        self.replay_evidence().check_input(T::media(input), T::picture(input))
    }

    pub(crate) fn replay_evidence(&self) -> AnalysisEvidence {
        T::evidence(&self.0)
    }

    /// Verify the media, decoder interpretation, controls and sample grid.
    pub fn validate_for(&self, capture: &Capture<T>) -> Result<&T, ClipAnalysisError> {
        self.validate_input(&capture.input)?;
        self.check_grid(&capture.request, capture.end, &capture.frames)
    }

    /// Verify the clip-local schedule for prepared replay. Publication and
    /// transfer additionally require full input evidence via [Self::validate_for].
    pub fn validate_clip(
        &self,
        clip: &Clip,
        rate: Rational,
        request: &T::Request,
    ) -> Result<&T, ClipAnalysisError> {
        if clip.media_asset_id() != Some(self.0.source().asset) {
            return Err(ClipAnalysisError::Stale);
        }
        let end = clip.clip_time_out().map_err(GridError::Clip)?;
        let frames = frame_requests(clip, rate, MAX_TRACK_FRAMES)?;
        self.check_grid(request, end, &frames)
    }

    fn check_grid(
        &self,
        request: &T::Request,
        end: TimelineTime,
        frames: &[FrameRequest],
    ) -> Result<&T, ClipAnalysisError> {
        let tracks = self.0.tracks();
        if !tracks.matches_request(request)?
            || self.0.end() != end
            || self.0.targets().len() != frames.len()
            || frames.iter().zip(self.0.targets()).enumerate().any(|(i, (frame, target))| {
                Some(frame.time) != tracks.time_at(i) || frame.source != *target
            })
        {
            return Err(ClipAnalysisError::Stale);
        }
        Ok(tracks)
    }
}

#[cfg(test)]
mod tests;
