//! One-shot handoff between the Playback and Still owners at a drained EOF.
//! The receiving Session opens its own input and codec before checking identity.
//! No decoder, surface pool, scaler, demux cursor or output pixel contract moves.

use super::*;

#[derive(Debug, PartialEq, Eq)]
struct SoftwareSource {
    path: PathBuf,
    fingerprint: MediaFileFingerprint,
    requested_stream: Option<u32>,
    stream: usize,
    clock: (i32, i32, i64),
    codec: ffmpeg::codec::Id,
    backend: PreviewDecodeBackend,
    device: Option<HwAccelDeviceSelector>,
    color: PreviewSourceColorContract,
    fields: super::super::PreviewSourceFieldProcessing,
}

impl SoftwareSource {
    fn of(session: &PreviewDecodeSession) -> Option<Self> {
        if !session.fingerprint.authorizes_reuse()
            || !matches!(session.decoder, PreviewCodec::Ffmpeg(_))
            || session.hardware_decode_request != PreviewHardwareDecodeRequest::Auto
            || session.hardware_device_context.is_some()
            || session._hardware_decode_context_state.is_some()
            || session.backend == PreviewDecodeBackend::ExternalFfmpegCpuRgba
            || !session.packet_source.as_ref().is_some_and(PreviewPacketSource::is_healthy)
        {
            return None;
        }
        Some(Self {
            path: session.path.clone(),
            fingerprint: session.fingerprint,
            requested_stream: session.requested_video_stream_index,
            stream: session.stream_index,
            clock: (
                session.stream_tb.0,
                session.stream_tb.1,
                session.stream_start_pts,
            ),
            codec: session.codec_id,
            backend: session.backend,
            device: session.hardware_decode_device_selector,
            color: session.source_color,
            fields: session.field_processing,
        })
    }
}

pub(super) struct SoftwareTail {
    source: SoftwareSource,
    pair: [RetainedDecodedCandidate; 2],
}

impl std::fmt::Debug for SoftwareTail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoftwareTail")
            .field("stream", &self.source.stream)
            .finish_non_exhaustive()
    }
}

impl SoftwareTail {
    pub(super) fn take_from(session: &mut PreviewDecodeSession) -> Option<Self> {
        if !session.reached_eof
            || session.duplicate_decoded_pts.is_some()
            || session.field_processor.requires_temporal_preroll()
        {
            return None;
        }
        let source = SoftwareSource::of(session)?;
        // These are independently referenced software AVFrames already owned
        // by the forward window. Move them on retirement, without copying data.
        let mut last = session.playback_decode_window.pop_latest()?;
        let previous = session.playback_decode_window.pop_latest()?;
        if Some(last.extent.start_pts) != session.last_pts
            || last.extent.source != PreviewTemporalExtentSource::FrameDuration
            || previous.extent.source != PreviewTemporalExtentSource::SuccessorBoundary
            || previous.extent.end_pts() != Some(last.extent.start_pts)
            || previous.reserved_bytes().saturating_add(last.reserved_bytes())
                > PREVIEW_REVERSE_DECODE_WINDOW_BYTE_BUDGET
        {
            return None;
        }
        last.extent.source = PreviewTemporalExtentSource::TerminalDuration;
        Some(Self { source, pair: [previous, last] })
    }

    pub(super) fn offer_to(self, session: &mut PreviewDecodeSession) {
        if SoftwareSource::of(session).as_ref() != Some(&self.source) {
            return;
        }
        for candidate in self.pair {
            session.playback_decode_window.insert(
                candidate.extent.start_pts,
                candidate.reserved_bytes(),
                candidate,
            );
        }
    }
}
