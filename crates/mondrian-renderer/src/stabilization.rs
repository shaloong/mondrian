//! Freeze and analyze the exact media requests of a Clip.

use std::path::Path;

use crate::clip_motion::{AnalysisMediaInput, ClipAnalysisError};
use mondrian_core::{
    mask_data::MaskTrackingSettings, ExecutionCancellationToken, MediaFileFingerprint, Rational,
    SourceSampleTarget, TimelineTime,
};
use mondrian_effects::tracking::{trajectories::MAX_TRACK_FRAMES, PointTrackingFrame};
use mondrian_effects::{
    stabilization::{
        StabilizationAnalysis, StabilizationAnalyzer, StabilizationError, StabilizationMethod,
        StabilizationRecord, StabilizationSource,
    },
    TrackingFrame,
};
use mondrian_media::PreviewDecodeSessionContext;
use mondrian_timeline::Clip;

/// Failure to freeze or decode an exact set of camera observations for a Clip.
#[derive(Debug, thiserror::Error)]
pub enum ClipStabilizationError {
    /// A Clip or exact Sequence clock rejected the source request.
    #[error(transparent)]
    Clip(#[from] mondrian_core::MondrianError),
    /// Invalid exact frame grid or a time arithmetic failure.
    #[error(transparent)]
    Time(#[from] mondrian_core::TimelineTimeError),
    /// Source or observation evidence is invalid or stale.
    #[error(transparent)]
    Analysis(#[from] StabilizationError),
    /// The cost of the frozen request exceeded its owner's admission limit.
    #[error("stabilization request exceeds the admitted {0} frames")]
    FrameLimit(usize),
    /// Shared working-space source interpretation or conversion failed.
    #[error(transparent)]
    Input(#[from] ClipAnalysisError),
    /// The CPU decoder did not return an analyzable image.
    #[error("stabilization could not decode frame at Clip time {time}: {reason}")]
    Decode {
        /// Exact author time associated with this decoding attempt.
        time: TimelineTime,
        /// Decoder or input adaptation detail.
        reason: String,
    },
}

use crate::media_analysis::{
    analysis_request, frame_requests, source_sample, FrameRequest, GridError,
};

impl From<GridError> for ClipStabilizationError {
    fn from(value: GridError) -> Self {
        match value {
            GridError::Clip(err) => Self::Clip(err),
            GridError::Time(err) => Self::Time(err),
            GridError::FrameLimit(limit) => Self::FrameLimit(limit),
            GridError::InvalidInterval => StabilizationError::InvalidTimeRange.into(),
        }
    }
}

/// Immutable capture suitable for dispatch to a media analysis worker.
#[derive(Debug)]
pub struct ClipStabilizationCapture {
    input: AnalysisMediaInput,
    rate: Rational,
    settings: MaskTrackingSettings,
    method: StabilizationMethod,
    frames: Vec<FrameRequest>,
    end: TimelineTime,
}

impl ClipStabilizationCapture {
    /// Freeze half-open Clip membership and exact source requests on the Sequence frame grid.
    ///
    /// Also capture the exact Clip in-point when it falls between Sequence samples. This
    /// keeps the first fraction of the Clip covered during subframe preview or export.
    pub fn new(
        clip: &Clip,
        input: AnalysisMediaInput,
        frame_rate: Rational,
        settings: MaskTrackingSettings,
        method: StabilizationMethod,
        frame_limit: usize,
    ) -> Result<Self, ClipStabilizationError> {
        let source = input.source;
        if clip.media_asset_id() != Some(source.asset) || !source.media.authorizes_reuse() {
            return Err(StabilizationError::StaleSource.into());
        }
        settings.validate()?;
        let frames = frame_requests(clip, frame_rate, frame_limit.min(MAX_TRACK_FRAMES))?;
        Ok(Self {
            input,
            rate: frame_rate,
            settings,
            method,
            frames,
            end: clip.clip_time_out()?,
        })
    }

    /// Number of image samples in this frozen capture, including its reference image.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the capture has no sample requests.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Decode and track the frozen inputs through the application's FFmpeg adapter.
    pub fn analyze_media(
        &self,
        path: &Path,
        decoder: &mut PreviewDecodeSessionContext,
        cancellation: &ExecutionCancellationToken,
        progress: impl FnMut(usize, usize),
    ) -> Result<StabilizationRecord, ClipStabilizationError> {
        if cancellation.is_canceled() {
            return Err(StabilizationError::Canceled.into());
        }
        if MediaFileFingerprint::capture(path) != self.input.source.media {
            return Err(StabilizationError::StaleSource.into());
        }
        let mut session = crate::RenderCpuColorExecutionSession::default();
        let record = self.analyze(
            |time, source| {
                let request = analysis_request(
                    path,
                    self.input.source,
                    source,
                    self.input.color,
                    Some(self.settings.analysis_max_dimension),
                );
                let frame = self
                    .input
                    .decode_working(
                        request,
                        time,
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        decoder,
                        &mut session,
                        cancellation,
                    )
                    .map_err(|e| {
                        if cancellation.is_canceled() {
                            ClipStabilizationError::Analysis(StabilizationError::Canceled)
                        } else {
                            e.into()
                        }
                    })?
                    .into_rgba_f32();
                let image =
                    PointTrackingFrame::from_working_frame(frame, || cancellation.is_canceled())
                        .map_err(StabilizationError::from)?;
                TrackingFrame::from_covered_rgba_f32_bounded(
                    image.width(),
                    image.height(),
                    image.pixels(),
                    self.settings.analysis_max_dimension,
                )
                .map_err(|error| ClipStabilizationError::Decode { time, reason: error.to_string() })
            },
            cancellation,
            progress,
        )?;
        if MediaFileFingerprint::capture(path) != self.input.source.media {
            return Err(StabilizationError::StaleSource.into());
        }
        Ok(record)
    }

    fn analyze(
        &self,
        mut decode: impl FnMut(
            TimelineTime,
            SourceSampleTarget,
        ) -> Result<TrackingFrame, ClipStabilizationError>,
        cancellation: &ExecutionCancellationToken,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<StabilizationRecord, ClipStabilizationError> {
        let mut analyzer = StabilizationAnalyzer::with_method(self.settings, self.method)?;
        for (index, frame) in self.frames.iter().enumerate() {
            if cancellation.is_canceled() {
                return Err(StabilizationError::Canceled.into());
            }
            let image = decode(frame.time, frame.source)?;
            analyzer.push_frame(frame.time, image, false, || cancellation.is_canceled())?;
            progress(index + 1, self.frames.len());
        }
        if cancellation.is_canceled() {
            return Err(StabilizationError::Canceled.into());
        }
        Ok(StabilizationRecord::new(
            self.input.source,
            self.input.identity()?,
            self.rate,
            self.settings,
            self.frames.iter().map(|frame| frame.source).collect(),
            analyzer.finish(self.end)?,
        )?)
    }
}

/// Recheck the worker's frozen color and media decisions before publication.
pub fn validate_stabilization_input(
    record: &StabilizationRecord,
    input: &AnalysisMediaInput,
) -> Result<(), ClipStabilizationError> {
    if record.source() != input.source || record.input_identity() != input.identity()? {
        return Err(StabilizationError::StaleSource.into());
    }
    Ok(())
}

/// Verify a frozen analysis against the current Clip and resolved media revision before use.
pub fn stabilization_analysis_for_clip<'a>(
    record: &'a StabilizationRecord,
    clip: &Clip,
    source: StabilizationSource,
    settings: MaskTrackingSettings,
    rate: Rational,
) -> Result<&'a StabilizationAnalysis, ClipStabilizationError> {
    if clip.media_asset_id() != Some(source.asset) || record.rate() != rate {
        return Err(StabilizationError::StaleSource.into());
    }
    let analysis = record.analysis_for_source(source, settings, |time| {
        clip.clip_to_timeline_time(time)
            .and_then(|position| source_sample(clip, position))
            .ok()
    })?;
    let (start, end) = analysis.analysis_interval();
    if clip.clip_time_in < start || clip.clip_time_out()? > end {
        return Err(StabilizationError::OutsideAnalysis.into());
    }
    Ok(analysis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{
        AssetId, ColorSpace, MediaFileChangeStamp, MediaFileObjectIdentity, TimeScale,
    };
    use mondrian_effects::stabilization::{
        StabilizationFraming, StabilizationLink, StabilizationMotion,
    };
    use mondrian_media::DecodedVideoRangeContract;

    fn time(numerator: i64, denominator: i64) -> TimelineTime {
        TimelineTime::new(numerator, denominator).unwrap()
    }

    fn media(source: StabilizationSource) -> AnalysisMediaInput {
        AnalysisMediaInput {
            source,
            color: mondrian_media::PreviewSourceColorContract::new(
                ColorSpace::Rec709,
                DecodedVideoRangeContract::OverrideLimited,
            ),
            alpha: Default::default(),
            engine: Default::default(),
            working_space: mondrian_core::WorkingColorSpace::LinearRec709,
            tone_map: false,
        }
    }

    fn fixture_source() -> StabilizationSource {
        StabilizationSource {
            asset: AssetId::new(),
            video_stream: 0,
            media: MediaFileFingerprint {
                len: Some(514),
                modified_secs: Some(31),
                modified_nanos: Some(3),
                object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
                change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 42, nanoseconds: 0 }),
            },
        }
    }

    #[test]
    fn off_grid_in_point_and_reverse_source_samples_are_frozen_exactly() {
        let source = fixture_source();
        let mut clip = Clip::new(source.asset, time(1, 100), time(1, 5)).unwrap();
        clip.set_constant_source_time_map(TimelineTime::ONE, TimeScale::NEGATIVE_ONE)
            .unwrap();
        let settings = MaskTrackingSettings::default();
        let rate = Rational::new(10, 1);
        assert!(matches!(
            ClipStabilizationCapture::new(
                &clip,
                media(source),
                rate,
                settings,
                StabilizationMethod::Translation,
                2
            ),
            Err(ClipStabilizationError::FrameLimit(2))
        ));
        let capture = ClipStabilizationCapture::new(
            &clip,
            media(source),
            rate,
            settings,
            StabilizationMethod::Translation,
            3,
        )
        .unwrap();
        assert_eq!(
            capture.frames.iter().map(|frame| frame.time).collect::<Vec<_>>(),
            [TimelineTime::ZERO, time(9, 100), time(19, 100)]
        );
        assert_eq!(
            capture.frames[0].source,
            SourceSampleTarget::strict_predecessor(TimelineTime::ONE)
        );
        assert_eq!(
            capture.frames[2].source,
            SourceSampleTarget::strict_predecessor(time(81, 100))
        );
        let cancellation = ExecutionCancellationToken::new();
        let mut decoded = Vec::new();
        let canceled = ExecutionCancellationToken::new();
        let discarded = capture.analyze(
            |_, _| Ok(TrackingFrame::new(40, 40, vec![0.3; 1600]).unwrap()),
            &canceled,
            |done, total| {
                if done == total {
                    canceled.cancel();
                }
            },
        );
        assert!(matches!(
            discarded,
            Err(ClipStabilizationError::Analysis(
                StabilizationError::Canceled
            ))
        ));
        let record = capture
            .analyze(
                |_, target| {
                    decoded.push(target);
                    Ok(TrackingFrame::new(40, 40, vec![0.3; 1600]).unwrap())
                },
                &cancellation,
                |_, _| {},
            )
            .unwrap();
        assert_eq!(decoded.len(), 3);
        assert!(stabilization_analysis_for_clip(
            &record,
            &clip,
            source,
            settings,
            Rational::FPS_30
        )
        .is_err());
        validate_stabilization_input(&record, &media(source)).unwrap();
        let mut changed = media(source);
        changed.tone_map = true;
        assert!(validate_stabilization_input(&record, &changed).is_err());
        clip.position = time(9, 1);
        let analysis =
            stabilization_analysis_for_clip(&record, &clip, source, settings, rate).unwrap();
        assert_eq!(
            analysis.analysis_interval(),
            (TimelineTime::ZERO, time(1, 5))
        );
        clip.media_interpretation_mut().unwrap().frame_rate_override = Some(Rational::FPS_30);
        assert!(matches!(
            stabilization_analysis_for_clip(&record, &clip, source, settings, rate),
            Err(ClipStabilizationError::Analysis(
                StabilizationError::StaleSource
            ))
        ));
        let interpreted = ClipStabilizationCapture::new(
            &clip,
            media(source),
            rate,
            settings,
            StabilizationMethod::Translation,
            3,
        )
        .unwrap();
        assert_ne!(interpreted.frames[0].source, decoded[0]);
        assert_eq!(
            interpreted.frames[0].source,
            clip.media_interpretation().unwrap().resolve_source_sample(decoded[0]).unwrap()
        );
        clip.media_interpretation_mut().unwrap().frame_rate_override = None;
        clip.set_source_origin(time(103, 100)).unwrap();
        assert!(matches!(
            stabilization_analysis_for_clip(&record, &clip, source, settings, rate),
            Err(ClipStabilizationError::Analysis(
                StabilizationError::StaleSource
            ))
        ));
    }

    #[test]
    fn stabilization_capture_decodes_real_media_and_replays_after_serialization() {
        let dir = tempfile::tempdir().unwrap();
        let (path, [width, height]) = crate::media_analysis::translation_fixture(dir.path());
        let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, time(2, 5)).unwrap();
        let source = StabilizationSource {
            asset: clip.media_asset_id().unwrap(),
            media: MediaFileFingerprint::capture(&path),
            video_stream: 0,
        };
        let settings = MaskTrackingSettings { search_radius: 10, ..Default::default() };
        let captured = ClipStabilizationCapture::new(
            &clip,
            media(source),
            Rational::new(10, 1),
            settings,
            StabilizationMethod::Translation,
            4,
        )
        .unwrap();

        let mut decoder = PreviewDecodeSessionContext::new();
        let cancellation = ExecutionCancellationToken::new();
        let mut events = Vec::new();
        let record = captured
            .analyze_media(&path, &mut decoder, &cancellation, |completed, total| {
                events.push((completed, total))
            })
            .unwrap();
        assert_eq!(events, [(1, 4), (2, 4), (3, 4), (4, 4)]);
        let bytes = serde_json::to_vec(&record).unwrap();
        let reopened = serde_json::from_slice(&bytes).unwrap();
        let analysis =
            stabilization_analysis_for_clip(&reopened, &clip, source, settings, Rational::FPS_10)
                .unwrap();
        assert!(analysis.samples()[1..]
            .iter()
            .all(|sample| matches!(sample.link, StabilizationLink::Measured(_))));
        let render_path = analysis
            .prepare_path(
                StabilizationMotion::Lock,
                StabilizationFraming::ExposeEdges,
                1.0,
                || false,
            )
            .unwrap();
        let last = render_path.view_at(time(3, 10)).unwrap();
        let dx = last.source_offset[0] * f64::from(width);
        eprintln!("decoded stabilization path offset at 3/10: {dx:.6} pixels");
        assert!((dx - 9.0).abs() < 0.15);
        assert!((last.source_offset[1] * f64::from(height)).abs() < 0.15);
        verify_history(&clip, &reopened, &path, &mut decoder);
        drop(decoder);
        std::fs::write(&path, b"different media revision").unwrap();
        let stale = captured.analyze_media(
            &path,
            &mut PreviewDecodeSessionContext::new(),
            &cancellation,
            |_, _| {},
        );
        assert!(matches!(
            stale,
            Err(ClipStabilizationError::Analysis(
                StabilizationError::StaleSource
            ))
        ));
    }

    // Exercise both program policies with an actual decoded image pair. The
    // earlier read must terminate at the stabilizer's entering edge.
    fn verify_history(
        clip: &Clip,
        record: &StabilizationRecord,
        path: &Path,
        decoder: &mut PreviewDecodeSessionContext,
    ) {
        use crate::PreparedVisualProgram;
        use mondrian_core::{
            timeline_data::{TimelineClipEndpointContext, TimelineClipExecutionRef},
            PropertyValue, VisualSourceRetime,
        };
        use mondrian_effects::{
            instantiate_effect_node, AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy,
            EffectExecutionSession, EffectProcessorControl, EffectType,
        };
        let mut sequence = mondrian_timeline::Sequence::new("stabilized history");
        sequence.settings.frame_rate = Rational::FPS_10;
        sequence.settings.color.working_color_space =
            mondrian_core::WorkingColorSpace::LinearRec709;
        let mut clip = clip.clone();
        let id = clip.id;
        let kind = EffectType::Stabilizer;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        record.store_in_effect(&mut effect).unwrap();
        for (name, value) in [
            ("result", PropertyValue::Enum("lock".into())),
            ("framing", PropertyValue::Enum("temporal_fill".into())),
            ("fill_feather", PropertyValue::Float(0.)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                .unwrap();
        }
        clip.add_effect_node(effect);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: id,
            clip_time: time(1, 10),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        let input = media(record.source());
        let mut session = crate::RenderCpuColorExecutionSession::default();
        let mut decode = |time, target| {
            input
                .decode_working(
                    analysis_request(path, input.source, target, input.color, None),
                    time,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    decoder,
                    &mut session,
                    &ExecutionCancellationToken::new(),
                )
                .unwrap()
        };
        let current = decode(
            placement.clip_time,
            SourceSampleTarget::covering(placement.clip_time),
        );
        let mut outputs = Vec::new();
        for preview in [false, true] {
            let program = if preview {
                PreparedVisualProgram::prepare_for_auxiliary_preview(&sequence)
            } else {
                PreparedVisualProgram::prepare(&sequence)
            }
            .unwrap();
            let graph = if preview {
                program.evaluate_clip_effects_for_auxiliary_preview(id, placement.clip_time, &[])
            } else {
                program.evaluate_clip_effects(id, placement.clip_time)
            }
            .unwrap();
            let (stage, binding) =
                graph.input_history_binding(0).expect("measured preceding picture");
            assert_eq!(binding.offset(), time(-1, 10));
            let historical = program
                .prepare_clip_effect_input_sample(
                    placement,
                    stage,
                    VisualSourceRetime {
                        time_offset: binding.offset(),
                        ..Default::default()
                    },
                    sequence.time_base(),
                )
                .unwrap()
                .unwrap();
            assert_eq!(
                historical.sample().placement().clip_time,
                TimelineTime::ZERO
            );
            assert!(!historical.sample().time().out_of_range);
            assert!(historical.graph().stabilization_sources().next().is_none());
            let target = historical.sample().source().unwrap().source_sample;
            assert_eq!(target, SourceSampleTarget::covering(TimelineTime::ZERO));
            let old = decode(TimelineTime::ZERO, target);
            let inputs = [AuxiliaryFloatInput {
                slot: 0,
                raster: AuxiliaryFloatFrame::new(
                    crate::timeline_auxiliary_frame_view(&old),
                    AuxiliaryPolicy::MATCH_PRIMARY,
                ),
            }];
            let output = EffectExecutionSession::default()
                .apply_compiled_rgba_f32_with_auxiliary(
                    crate::timeline_auxiliary_frame_view(&current),
                    &graph,
                    0,
                    &inputs,
                    &mut EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            let w = old.rgba_f32().width as usize;
            let edge = (w - 1..output.pixels().len()).step_by(w);
            assert!(edge
                .clone()
                .any(|i| (old.rgba_f32().data[i][0] - current.rgba_f32().data[i][0]).abs() > 0.1));
            for i in edge {
                let expected = old.rgba_f32().data[i];
                let actual = output.pixels()[i];
                assert!(
                    (0..4).all(|k| (expected[k] - actual[k]).abs() < 1e-4),
                    "{i}: {actual:?} vs {expected:?}"
                );
            }
            outputs.push(output.pixels().to_vec());
        }
        assert_eq!(outputs[0], outputs[1]);
    }
}
