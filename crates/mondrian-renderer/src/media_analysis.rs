//! One exact request clock for analyses of decoded clip media.
use mondrian_core::{FramePosition, FrameRounding, Rational, SourceSampleTarget, TimelineTime};
use mondrian_effects::tracking::AnalysisSource;
use mondrian_media::{PreviewDecodeAccessMode, PreviewDecodeRequest, PreviewSourceColorContract};
use mondrian_timeline::Clip;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameRequest {
    pub time: TimelineTime,
    pub source: SourceSampleTarget,
}

#[cfg(test)]
pub(crate) fn translation_fixture(dir: &Path) -> (std::path::PathBuf, [u32; 2]) {
    let (width, height) = (160u32, 96u32);
    for index in 0..4 {
        let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
        for y in 0..height {
            for x in 0..width {
                let x = x.wrapping_sub(index * 3);
                let hash = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
                let hash = (hash ^ (hash >> 16)).wrapping_mul(0x7feb_352d);
                ppm.extend([hash as u8; 3]);
            }
        }
        std::fs::write(dir.join(format!("frame{index:02}.ppm")), ppm).unwrap();
    }
    let path = dir.join("jitter.mkv");
    let status = mondrian_media::ffmpeg_command().expect("FFmpeg fixture capability")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-framerate", "10", "-i"])
            .arg(dir.join("frame%02d.ppm"))
            .args(["-c:v", "ffv1", "-vf", "scale=out_range=tv,format=yuv420p,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709"])
            .arg(&path).status().unwrap();
    assert!(status.success());
    (path, [width, height])
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum GridError {
    #[error(transparent)]
    Clip(#[from] mondrian_core::MondrianError),
    #[error(transparent)]
    Time(#[from] mondrian_core::TimelineTimeError),
    #[error("clip has an empty analysis interval")]
    InvalidInterval,
    #[error("analysis request exceeds the admitted {0} frames")]
    FrameLimit(usize),
}

/// Keep the off-grid in point and exclude the exact out point. Reverse playback
/// retains the strict-predecessor sampling policy all the way to the decoder.
pub(crate) fn frame_requests(
    clip: &Clip,
    frame_rate: Rational,
    frame_limit: usize,
) -> Result<Vec<FrameRequest>, GridError> {
    let end_position = clip.end_position()?;
    if end_position <= clip.position {
        return Err(GridError::InvalidInterval);
    }
    let first = clip.position.to_frame_position(frame_rate, FrameRounding::Ceil)?.frame;
    let last = end_position.to_frame_position(frame_rate, FrameRounding::Ceil)?.frame;
    let time_base = Rational::new(frame_rate.den, frame_rate.num);
    let frame_time =
        |frame| TimelineTime::from_frame_position(FramePosition::new(frame, time_base));
    let prepend = frame_time(first)? != clip.position;
    let count = (i128::from(last) - i128::from(first)) + i128::from(prepend);
    let count = usize::try_from(count)
        .ok()
        .filter(|count| *count <= frame_limit)
        .ok_or(GridError::FrameLimit(frame_limit))?;
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(count)
        .map_err(|_| GridError::FrameLimit(frame_limit))?;
    let mut add = |position| -> Result<(), GridError> {
        frames.push(FrameRequest {
            time: clip.timeline_to_clip_time(position)?,
            source: source_sample(clip, position)?,
        });
        Ok(())
    };
    if prepend {
        add(clip.position)?;
    }
    for frame in first..last {
        add(frame_time(frame)?)?;
    }
    Ok(frames)
}

pub(crate) fn source_sample(
    clip: &Clip,
    position: TimelineTime,
) -> mondrian_core::Result<SourceSampleTarget> {
    let target = clip.timeline_to_source_sample(position)?;
    match clip.media_interpretation() {
        Some(interpretation) => Ok(interpretation.resolve_source_sample(target)?),
        None => Ok(target),
    }
}

pub(crate) fn analysis_request(
    path: &Path,
    source: AnalysisSource,
    target: SourceSampleTarget,
    color: PreviewSourceColorContract,
    max_dimension: Option<u32>,
) -> PreviewDecodeRequest<'_> {
    PreviewDecodeRequest::new(
        path,
        target,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        color,
    )
    .with_video_stream_index(source.video_stream)
    .with_max_size(max_dimension, max_dimension)
    .with_fingerprint(source.media)
}
