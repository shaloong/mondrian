//! 媒体文件元数据探针
//!
//! 使用 FFmpeg `avformat_open_input` 读取媒体文件的流信息。对已经由
//! CICP/容器信息识别为 HDR 的视频，额外解码首帧以捕获只存在于
//! `AVFrameSideData` 的静态/动态 HDR 元数据。图片文件在容器未报告
//! 帧数时最多解码到第二帧或 EOF，以区分已证明单帧与动画/未知输入。

use crate::audio_source::exact_signal_layout_from_ffmpeg_mask;
use crate::decoder::decoded_video_range_from_ffmpeg;
use ffmpeg_next as ffmpeg;
use mondrian_core::icc::parse_icc_display_profile;
use mondrian_core::timeline_data::FieldOrder;
use mondrian_core::types::*;
pub use mondrian_core::{
    is_picture_file_extension, resolve_video_color_metadata_declarations, AudioCodec,
    AudioStreamInfo, ChannelLayout, DecodedVideoRange, DetectedColorInterpretation, MediaInfo,
    MediaProbeSnapshot, PictureFieldTransportOrder, PictureOrientation, PictureStreamMetadata,
    PixelFormat, ProResVariant, ProvenVideoSampling, SampleAspectRatio, VideoCodec,
    VideoCodecProfile, VideoColorDetectionMethod, VideoColorInterpretationConfidence,
    VideoColorInterpretationEvidence, VideoColorInterpretationWarning, VideoColorMetadata,
    VideoColorMetadataDeclaration, VideoColorMetadataDeclarationResolution, VideoColorMetadataHint,
    VideoColorMetadataHintAuthority, VideoColorMetadataHintScope, VideoColorSpaceSource,
    VideoColorTag, VideoHdrMetadataSummary, VideoHdrSideDataKind, VideoSamplingConvention,
    VideoStreamInfo,
};
#[cfg(test)]
use mondrian_core::{AudioChannelLayout, AudioChannelPosition};
use mondrian_core::{
    SmpteCountingMode, SmpteTimecodeReference, VideoContentLightMetadata, VideoHdrChromaticity,
    VideoHdrMetadataPayload, VideoHdrRational, VideoIccProfileMetadata,
    VideoMasteringDisplayLuminance, VideoMasteringDisplayMetadata, VideoMasteringDisplayPrimaries,
};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::os::raw::c_int;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
struct IccColorProfileHint {
    mapping: mondrian_core::icc::IccColorSpaceMapping,
    profile_name: Option<String>,
}

/// Diagnostic snapshot of a video stream's color metadata interpretation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoColorDiagnostic {
    /// Encoded quantization range reported by FFmpeg.
    #[serde(default)]
    pub color_range: DecodedVideoRange,
    /// Proven physical sampling family used to validate matrix obligations.
    #[serde(default)]
    pub sampling: Option<ProvenVideoSampling>,
    /// Structured interpretation of automatic color metadata.
    pub interpretation: DetectedColorInterpretation,
    /// Raw CICP-style metadata captured from FFmpeg, when available.
    pub metadata: Option<VideoColorMetadata>,
    /// Metadata hints that contributed to identifying acquisition/log color space.
    #[serde(default)]
    pub metadata_hints: Vec<VideoColorMetadataHint>,
    /// HDR-related stream side-data summaries.
    #[serde(default)]
    pub hdr_metadata: Vec<VideoHdrMetadataSummary>,
}

/// Machine-readable issue summary for a probed video stream's color metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoColorDiagnosticIssueSummary {
    /// Executable metadata identity, excluding diagnostic-only suggestions.
    pub executable_color_space: Option<ColorSpace>,
    /// Confidence of the automatic interpretation.
    pub confidence: VideoColorInterpretationConfidence,
    /// Source state for the color metadata decision.
    pub source: VideoColorSpaceSource,
    /// Method that produced the color metadata decision.
    pub method: VideoColorDetectionMethod,
    /// Whether raw CICP/FFmpeg metadata was captured.
    pub has_raw_cicp_metadata: bool,
    /// Number of metadata hints captured from container and stream metadata.
    pub metadata_hint_count: u64,
    /// Number of interpretation evidence records.
    pub evidence_count: u64,
    /// Number of interpretation warnings.
    pub warning_count: u64,
    /// Number of multiple-hint ambiguity warnings.
    pub multiple_metadata_hints: u64,
    /// Number of ignored metadata hints across multiple-hint warnings.
    pub ignored_metadata_hints: u64,
    /// Number of warnings where a metadata hint overrode conflicting CICP tags.
    pub metadata_hint_overrides_cicp_tags: u64,
    /// Number of warnings where stronger evidence overrode free-form metadata hints.
    pub lower_priority_metadata_hints: u64,
    /// Number of lower-priority metadata hints retained but not selected.
    pub ignored_lower_priority_metadata_hints: u64,
    /// Number of partial CICP inference warnings.
    pub partial_cicp_tags: u64,
    /// Number of missing CICP warnings.
    pub missing_cicp_tags: u64,
    /// Number of unsupported CICP warnings.
    pub unsupported_cicp_tags: u64,
    /// Number of decoder-unavailable warnings.
    pub decoder_unavailable: u64,
    /// Number of HDR side-data records captured.
    pub hdr_side_data_count: u64,
    /// Whether mastering-display HDR metadata was present.
    pub has_mastering_display_metadata: bool,
    /// Whether content-light HDR metadata was present.
    pub has_content_light_metadata: bool,
    /// Whether HDR10+ side data was present.
    pub has_dynamic_hdr10_plus: bool,
    /// Whether Dolby Vision configuration side data was present.
    pub has_dolby_vision_config: bool,
    /// Whether ICC profile side data was present.
    pub has_icc_profile: bool,
    /// Number of ICC-vs-CICP mismatch warnings.
    #[serde(default)]
    pub icc_cicp_mismatch: u64,
    /// Number of parsed but unmapped ICC profile warnings.
    #[serde(default)]
    pub icc_profile_unmapped: u64,
    /// Whether the stream has warnings that should be shown to users.
    pub has_user_visible_warnings: bool,
}

/// Aggregated issue summary across multiple probed video color diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VideoColorDiagnosticIssueAggregate {
    /// Number of diagnostics aggregated.
    pub diagnostics: u64,
    /// Diagnostics that resolved to an explicit Mondrian color space.
    pub diagnostics_with_executable_color_space: u64,
    /// Diagnostics that carried one or more user-visible warnings.
    pub diagnostics_with_warnings: u64,
    /// Diagnostics that preserved raw CICP/FFmpeg metadata.
    pub diagnostics_with_raw_cicp_metadata: u64,
    /// Diagnostics that carried one or more metadata hints.
    pub diagnostics_with_metadata_hints: u64,
    /// Diagnostics that carried one or more HDR side-data records.
    pub diagnostics_with_hdr_metadata: u64,
    /// Diagnostics whose final decision came from metadata hints.
    pub method_metadata_hint: u64,
    /// Diagnostics whose final decision came from ICC profile metadata.
    #[serde(default)]
    pub method_icc_profile: u64,
    /// Diagnostics whose final decision came from CICP tags.
    pub method_cicp_tags: u64,
    /// Inputs using an OpenEXR file header for color interpretation.
    #[serde(default)]
    pub method_openexr_header: u64,
    /// Diagnostics that fell through to missing-metadata handling.
    pub method_missing_metadata: u64,
    /// Diagnostics whose CICP tags were present but unsupported.
    pub method_unsupported_cicp_tags: u64,
    /// Diagnostics that could not probe due to decoder unavailability.
    pub method_decoder_unavailable: u64,
    /// Diagnostics reported with high confidence.
    pub confidence_high: u64,
    /// Diagnostics reported with medium confidence.
    pub confidence_medium: u64,
    /// Diagnostics reported with low confidence.
    pub confidence_low: u64,
    /// Diagnostics reported with no confidence.
    pub confidence_none: u64,
    /// Total metadata hints observed across all diagnostics.
    pub metadata_hint_count: u64,
    /// Total evidence records observed across all diagnostics.
    pub evidence_count: u64,
    /// Total warnings observed across all diagnostics.
    pub warning_count: u64,
    /// Total multiple-hint ambiguity warnings.
    pub multiple_metadata_hints: u64,
    /// Total ignored metadata hints across multiple-hint warnings.
    pub ignored_metadata_hints: u64,
    /// Total hint-vs-CICP conflict warnings.
    pub metadata_hint_overrides_cicp_tags: u64,
    /// Total warnings where stronger evidence overrode free-form metadata hints.
    pub lower_priority_metadata_hints: u64,
    /// Total lower-priority metadata hints retained but not selected.
    pub ignored_lower_priority_metadata_hints: u64,
    /// Total partial CICP inference warnings.
    pub partial_cicp_tags: u64,
    /// Total missing CICP warnings.
    pub missing_cicp_tags: u64,
    /// Total unsupported CICP warnings.
    pub unsupported_cicp_tags: u64,
    /// Total decoder-unavailable warnings.
    pub decoder_unavailable: u64,
    /// Total HDR side-data records observed across all diagnostics.
    pub hdr_side_data_count: u64,
    /// Diagnostics that carried mastering-display HDR metadata.
    pub diagnostics_with_mastering_display_metadata: u64,
    /// Diagnostics that carried content-light HDR metadata.
    pub diagnostics_with_content_light_metadata: u64,
    /// Diagnostics that carried HDR10+ metadata.
    pub diagnostics_with_dynamic_hdr10_plus: u64,
    /// Diagnostics that carried Dolby Vision configuration metadata.
    pub diagnostics_with_dolby_vision_config: u64,
    /// Diagnostics that carried ICC profile metadata.
    pub diagnostics_with_icc_profile: u64,
    /// Diagnostics with ICC-vs-CICP mismatch warnings.
    #[serde(default)]
    pub diagnostics_with_icc_cicp_mismatch: u64,
    /// Diagnostics containing parsed but unmapped ICC profiles.
    #[serde(default)]
    pub diagnostics_with_icc_profile_unmapped: u64,
}

impl VideoColorDiagnostic {
    /// Build a color diagnostic snapshot from probed stream metadata.
    pub fn from_stream(stream: &VideoStreamInfo) -> Self {
        Self {
            color_range: stream.color_range,
            sampling: stream.proven_sampling(),
            interpretation: stream.color_interpretation.clone(),
            metadata: stream.color_metadata.clone(),
            metadata_hints: stream.color_metadata_hints.clone(),
            hdr_metadata: stream.hdr_metadata.clone(),
        }
    }

    /// Return the sole metadata-derived identity allowed to drive pixels.
    pub fn executable_color_space(&self) -> Option<ColorSpace> {
        self.interpretation.executable_color_space_from_probe(
            self.sampling,
            self.metadata.as_ref(),
            &self.metadata_hints,
        )
    }

    /// Compact diagnostic representation for logs and export errors.
    pub fn summary(&self) -> String {
        let candidate = self
            .interpretation
            .candidate_color_space
            .map(|color_space| format!("{color_space:?}"))
            .unwrap_or_else(|| "None".to_string());
        let executable = self
            .executable_color_space()
            .map(|color_space| format!("{color_space:?}"))
            .unwrap_or_else(|| "None".to_string());
        let metadata = self
            .metadata
            .as_ref()
            .map(VideoColorMetadata::summary)
            .unwrap_or_else(|| "unavailable".to_string());
        let hints = if self.metadata_hints.is_empty() {
            "none".to_string()
        } else {
            self.metadata_hints
                .iter()
                .map(VideoColorMetadataHint::summary)
                .collect::<Vec<_>>()
                .join("|")
        };
        let hdr = if self.hdr_metadata.is_empty() {
            "none".to_string()
        } else {
            self.hdr_metadata
                .iter()
                .map(VideoHdrMetadataSummary::summary)
                .collect::<Vec<_>>()
                .join("|")
        };
        let warnings = if self.interpretation.warnings.is_empty() {
            "none".to_string()
        } else {
            self.interpretation
                .warnings
                .iter()
                .map(VideoColorInterpretationWarning::summary)
                .collect::<Vec<_>>()
                .join("|")
        };
        format!(
            "source={:?},method={:?},candidate={},executable={},range={:?},confidence={:?},overridable={},warnings={},metadata={},hints={},hdr={}",
            self.interpretation.source,
            self.interpretation.method,
            candidate,
            executable,
            self.color_range,
            self.interpretation.confidence,
            self.interpretation.user_overridable,
            warnings,
            metadata,
            hints,
            hdr
        )
    }

    /// Machine-readable issue summary for UI, export reports, and telemetry.
    pub fn issue_summary(&self) -> VideoColorDiagnosticIssueSummary {
        let mut summary = VideoColorDiagnosticIssueSummary {
            executable_color_space: self.executable_color_space(),
            confidence: self.interpretation.confidence,
            source: self.interpretation.source,
            method: self.interpretation.method,
            has_raw_cicp_metadata: self.metadata.is_some(),
            metadata_hint_count: self.metadata_hints.len() as u64,
            evidence_count: self.interpretation.evidence.len() as u64,
            warning_count: self.interpretation.warnings.len() as u64,
            multiple_metadata_hints: 0,
            ignored_metadata_hints: 0,
            metadata_hint_overrides_cicp_tags: 0,
            lower_priority_metadata_hints: 0,
            ignored_lower_priority_metadata_hints: 0,
            partial_cicp_tags: 0,
            missing_cicp_tags: 0,
            unsupported_cicp_tags: 0,
            decoder_unavailable: 0,
            hdr_side_data_count: self.hdr_metadata.len() as u64,
            has_mastering_display_metadata: false,
            has_content_light_metadata: false,
            has_dynamic_hdr10_plus: false,
            has_dolby_vision_config: false,
            has_icc_profile: false,
            icc_cicp_mismatch: 0,
            icc_profile_unmapped: 0,
            has_user_visible_warnings: !self.interpretation.warnings.is_empty(),
        };

        for warning in &self.interpretation.warnings {
            match warning {
                VideoColorInterpretationWarning::MultipleMetadataHints { ignored, .. } => {
                    summary.multiple_metadata_hints =
                        summary.multiple_metadata_hints.saturating_add(1);
                    summary.ignored_metadata_hints =
                        summary.ignored_metadata_hints.saturating_add(ignored.len() as u64);
                }
                VideoColorInterpretationWarning::MetadataHintOverridesCicpTags { .. } => {
                    summary.metadata_hint_overrides_cicp_tags =
                        summary.metadata_hint_overrides_cicp_tags.saturating_add(1);
                }
                VideoColorInterpretationWarning::DescriptiveMetadataHintInference { .. } => {}
                VideoColorInterpretationWarning::LowerPriorityMetadataHints { ignored, .. } => {
                    summary.lower_priority_metadata_hints =
                        summary.lower_priority_metadata_hints.saturating_add(1);
                    summary.ignored_lower_priority_metadata_hints = summary
                        .ignored_lower_priority_metadata_hints
                        .saturating_add(ignored.len() as u64);
                }
                VideoColorInterpretationWarning::PartialCicpTags { .. } => {
                    summary.partial_cicp_tags = summary.partial_cicp_tags.saturating_add(1);
                }
                VideoColorInterpretationWarning::MissingCicpTags => {
                    summary.missing_cicp_tags = summary.missing_cicp_tags.saturating_add(1);
                }
                VideoColorInterpretationWarning::UnsupportedCicpTags => {
                    summary.unsupported_cicp_tags = summary.unsupported_cicp_tags.saturating_add(1);
                }
                VideoColorInterpretationWarning::DecoderUnavailable => {
                    summary.decoder_unavailable = summary.decoder_unavailable.saturating_add(1);
                }
                VideoColorInterpretationWarning::IccCicpMismatch { .. } => {
                    summary.icc_cicp_mismatch = summary.icc_cicp_mismatch.saturating_add(1);
                }
                VideoColorInterpretationWarning::IccProfileUnmapped { .. } => {
                    summary.icc_profile_unmapped = summary.icc_profile_unmapped.saturating_add(1);
                }
            }
        }

        for hdr in &self.hdr_metadata {
            match hdr.kind {
                VideoHdrSideDataKind::MasteringDisplayMetadata => {
                    summary.has_mastering_display_metadata = true;
                }
                VideoHdrSideDataKind::ContentLightLevel => {
                    summary.has_content_light_metadata = true;
                }
                VideoHdrSideDataKind::DynamicHdr10Plus => {
                    summary.has_dynamic_hdr10_plus = true;
                }
                VideoHdrSideDataKind::DolbyVisionConfig => {
                    summary.has_dolby_vision_config = true;
                }
                VideoHdrSideDataKind::IccProfile => {
                    summary.has_icc_profile = true;
                }
            }
        }

        summary
    }
}

impl VideoColorDiagnosticIssueAggregate {
    /// Observe one diagnostic summary.
    pub fn observe_summary(&mut self, summary: VideoColorDiagnosticIssueSummary) {
        self.diagnostics = self.diagnostics.saturating_add(1);
        self.diagnostics_with_executable_color_space = self
            .diagnostics_with_executable_color_space
            .saturating_add(u64::from(summary.executable_color_space.is_some()));
        self.diagnostics_with_warnings = self
            .diagnostics_with_warnings
            .saturating_add(u64::from(summary.has_user_visible_warnings));
        self.diagnostics_with_raw_cicp_metadata = self
            .diagnostics_with_raw_cicp_metadata
            .saturating_add(u64::from(summary.has_raw_cicp_metadata));
        self.diagnostics_with_metadata_hints = self
            .diagnostics_with_metadata_hints
            .saturating_add(u64::from(summary.metadata_hint_count > 0));
        self.diagnostics_with_hdr_metadata = self
            .diagnostics_with_hdr_metadata
            .saturating_add(u64::from(summary.hdr_side_data_count > 0));
        self.metadata_hint_count =
            self.metadata_hint_count.saturating_add(summary.metadata_hint_count);
        self.evidence_count = self.evidence_count.saturating_add(summary.evidence_count);
        self.warning_count = self.warning_count.saturating_add(summary.warning_count);
        self.multiple_metadata_hints =
            self.multiple_metadata_hints.saturating_add(summary.multiple_metadata_hints);
        self.ignored_metadata_hints =
            self.ignored_metadata_hints.saturating_add(summary.ignored_metadata_hints);
        self.metadata_hint_overrides_cicp_tags = self
            .metadata_hint_overrides_cicp_tags
            .saturating_add(summary.metadata_hint_overrides_cicp_tags);
        self.lower_priority_metadata_hints = self
            .lower_priority_metadata_hints
            .saturating_add(summary.lower_priority_metadata_hints);
        self.ignored_lower_priority_metadata_hints = self
            .ignored_lower_priority_metadata_hints
            .saturating_add(summary.ignored_lower_priority_metadata_hints);
        self.partial_cicp_tags = self.partial_cicp_tags.saturating_add(summary.partial_cicp_tags);
        self.missing_cicp_tags = self.missing_cicp_tags.saturating_add(summary.missing_cicp_tags);
        self.unsupported_cicp_tags =
            self.unsupported_cicp_tags.saturating_add(summary.unsupported_cicp_tags);
        self.decoder_unavailable =
            self.decoder_unavailable.saturating_add(summary.decoder_unavailable);
        self.hdr_side_data_count =
            self.hdr_side_data_count.saturating_add(summary.hdr_side_data_count);
        self.diagnostics_with_mastering_display_metadata = self
            .diagnostics_with_mastering_display_metadata
            .saturating_add(u64::from(summary.has_mastering_display_metadata));
        self.diagnostics_with_content_light_metadata = self
            .diagnostics_with_content_light_metadata
            .saturating_add(u64::from(summary.has_content_light_metadata));
        self.diagnostics_with_dynamic_hdr10_plus = self
            .diagnostics_with_dynamic_hdr10_plus
            .saturating_add(u64::from(summary.has_dynamic_hdr10_plus));
        self.diagnostics_with_dolby_vision_config = self
            .diagnostics_with_dolby_vision_config
            .saturating_add(u64::from(summary.has_dolby_vision_config));
        self.diagnostics_with_icc_profile = self
            .diagnostics_with_icc_profile
            .saturating_add(u64::from(summary.has_icc_profile));
        self.diagnostics_with_icc_cicp_mismatch = self
            .diagnostics_with_icc_cicp_mismatch
            .saturating_add(summary.icc_cicp_mismatch);
        self.diagnostics_with_icc_profile_unmapped = self
            .diagnostics_with_icc_profile_unmapped
            .saturating_add(summary.icc_profile_unmapped);

        match summary.method {
            VideoColorDetectionMethod::MetadataHint => {
                self.method_metadata_hint = self.method_metadata_hint.saturating_add(1);
            }
            VideoColorDetectionMethod::IccProfile => {
                self.method_icc_profile = self.method_icc_profile.saturating_add(1);
            }
            VideoColorDetectionMethod::CicpTags => {
                self.method_cicp_tags = self.method_cicp_tags.saturating_add(1);
            }
            VideoColorDetectionMethod::OpenExrHeader => {
                self.method_openexr_header = self.method_openexr_header.saturating_add(1);
            }
            VideoColorDetectionMethod::MissingMetadata => {
                self.method_missing_metadata = self.method_missing_metadata.saturating_add(1);
            }
            VideoColorDetectionMethod::UnsupportedCicpTags => {
                self.method_unsupported_cicp_tags =
                    self.method_unsupported_cicp_tags.saturating_add(1);
            }
            VideoColorDetectionMethod::DecoderUnavailable => {
                self.method_decoder_unavailable = self.method_decoder_unavailable.saturating_add(1);
            }
        }

        match summary.confidence {
            VideoColorInterpretationConfidence::High => {
                self.confidence_high = self.confidence_high.saturating_add(1);
            }
            VideoColorInterpretationConfidence::Medium => {
                self.confidence_medium = self.confidence_medium.saturating_add(1);
            }
            VideoColorInterpretationConfidence::Low => {
                self.confidence_low = self.confidence_low.saturating_add(1);
            }
            VideoColorInterpretationConfidence::None => {
                self.confidence_none = self.confidence_none.saturating_add(1);
            }
        }
    }

    /// Observe one full video color diagnostic.
    pub fn observe(&mut self, diagnostic: &VideoColorDiagnostic) {
        self.observe_summary(diagnostic.issue_summary());
    }

    /// Aggregate multiple full video color diagnostics.
    pub fn from_diagnostics<'a, I>(diagnostics: I) -> Self
    where
        I: IntoIterator<Item = &'a VideoColorDiagnostic>,
    {
        let mut aggregate = Self::default();
        for diagnostic in diagnostics {
            aggregate.observe(diagnostic);
        }
        aggregate
    }
}

fn h264_sequence_range(
    parameters: &ffmpeg::codec::Parameters,
) -> Option<crate::h264_metadata::SequenceRange> {
    if parameters.id() != ffmpeg::codec::Id::H264 {
        return None;
    }
    // SAFETY: parameters owns the AVCodecParameters and extradata allocation.
    // The borrowed slice is bounded and used only during this synchronous probe.
    let raw = unsafe { &*parameters.as_ptr() };
    let length = usize::try_from(raw.extradata_size).ok()?;
    if raw.extradata.is_null() || length == 0 || length > 1024 * 1024 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(raw.extradata, length) };
    crate::h264_metadata::sequence_range(bytes)
}

/// Probe one file into the stable, immutable media contract.
///
/// This synchronous FFmpeg Adapter must run on bounded media execution owned
/// by its caller. It performs no Asset Library mutation.
pub fn probe_media_info(path: &Path) -> mondrian_core::Result<MediaProbeSnapshot> {
    let started_at = Instant::now();
    tracing::info!("Probing media file: {:?}", path);

    if !path.exists() {
        return Err(mondrian_core::MondrianError::MediaOpen {
            path: path.display().to_string(),
            reason: "文件不存在".to_string(),
        });
    }

    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    crate::ffmpeg_runtime::ensure_ffmpeg_initialized(path)?;
    let camera_raw = crate::camera_raw::probe_camera_raw_metadata(path)?;

    let mut input =
        ffmpeg::format::input(path).map_err(|e| mondrian_core::MondrianError::MediaOpen {
            path: path.display().to_string(),
            reason: e.to_string(),
        })?;

    let duration = if input.duration() > 0 {
        Duration::from_micros(input.duration() as u64)
    } else {
        Duration::ZERO
    };

    let container = input.format().name().to_lowercase();
    let container_color_hints =
        collect_color_metadata_hints(VideoColorMetadataHintScope::Container, &input.metadata());

    let mut video_streams = Vec::new();
    let mut audio_streams = Vec::new();

    for stream in input.streams() {
        let params = stream.parameters();
        // Album artwork is a container attachment, not a time-varying Media
        // Component. Its explicit disposition, not the file name or a missing
        // frame rate, distinguishes it from an ordinary picture stream.
        if stream.disposition().contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC) {
            continue;
        }
        match params.medium() {
            ffmpeg::media::Type::Video => {
                let picture = picture_stream_metadata(&stream, &params);
                let (stream_duration, stream_exact_duration) = video_stream_duration(
                    stream.duration(),
                    stream.time_base(),
                    stream.start_time(),
                    &container,
                    metadata_value(&stream.metadata(), "DURATION"),
                );
                let mut color_metadata_hints = collect_color_metadata_hints(
                    VideoColorMetadataHintScope::Stream,
                    &stream.metadata(),
                );
                color_metadata_hints.extend(container_color_hints.clone());
                color_metadata_hints.sort_by(metadata_hint_diagnostic_order);
                let hdr_metadata = collect_hdr_metadata_summaries(&stream);
                let mut width = 0;
                let mut height = 0;
                let mut pixel_format = PixelFormat::Yuv420p;
                let mut pixel_format_proven = false;
                let mut bit_depth = 8;
                let mut has_alpha = false;

                if let Ok(context) =
                    ffmpeg::codec::context::Context::from_parameters(params.clone())
                    && let Ok(decoder) = context.decoder().video()
                {
                    width = decoder.width();
                    height = decoder.height();
                    if let Some(probed_pixel_format) = map_pixel_format(decoder.format()) {
                        pixel_format = probed_pixel_format;
                        pixel_format_proven = true;
                    }
                    if let Some(raw) = camera_raw.as_ref() {
                        width = raw.width;
                        height = raw.height;
                        pixel_format = camera_raw_pixel_format(raw);
                        pixel_format_proven = true;
                    }
                    let mut color_range = decoded_video_range_from_ffmpeg(decoder.color_range());
                    let sequence_range = h264_sequence_range(&params);
                    bit_depth = pixel_format.bit_depth();
                    has_alpha = pixel_format.has_alpha();
                    let raw_color_metadata = capture_color_metadata(
                        decoder.color_primaries(),
                        decoder.color_transfer_characteristic(),
                        decoder.color_space(),
                    );
                    let exr_color = (params.id() == ffmpeg::codec::Id::EXR
                        && pixel_format_proven
                        && pixel_format.is_planar_float_rgb())
                    .then(|| openexr_color_from_header(path, width, height))
                    .flatten();
                    let mut color_interpretation = exr_color.unwrap_or_else(|| {
                        detect_color_space_from_metadata(
                            &raw_color_metadata,
                            &color_metadata_hints,
                            icc_color_profile_hint(&hdr_metadata).as_ref(),
                            pixel_format_proven.then_some(ProvenVideoSampling {
                                pixel_format,
                                bit_depth,
                                has_alpha,
                            }),
                        )
                    });
                    if color_range == DecodedVideoRange::Unknown
                        && pixel_format_proven
                        && let Some(range) = codec_defined_range(params.id(), pixel_format)
                    {
                        color_range = range;
                        color_interpretation.evidence.push(
                            VideoColorInterpretationEvidence::CodecDefinedRange {
                                codec: map_video_codec_with_profile(
                                    params.id(),
                                    ffmpeg::ffi::AV_PROFILE_UNKNOWN,
                                ),
                                range,
                            },
                        );
                    }
                    if let Some(sequence_range) = sequence_range {
                        color_interpretation.evidence.push(
                            VideoColorInterpretationEvidence::H264SequenceRange {
                                range: sequence_range.range,
                                defaulted: sequence_range.defaulted,
                            },
                        );
                        // An explicit container/decoder declaration keeps precedence.
                        // Decoded frame evidence and authored overrides still own
                        // per-frame resolution through DecodedVideoRangeContract.
                        if color_range == DecodedVideoRange::Unknown && pixel_format_proven {
                            color_range = sequence_range.range;
                        }
                    }
                    if pixel_format_proven
                        && let Some(convention) = probe_range_convention(
                            path,
                            stream.index(),
                            &params,
                            pixel_format,
                            color_range,
                            &raw_color_metadata,
                            &hdr_metadata,
                        )
                    {
                        color_interpretation.evidence.push(
                            VideoColorInterpretationEvidence::SamplingConvention {
                                codec: map_video_codec_with_profile(params.id(), unsafe {
                                    (*decoder.as_ptr()).profile
                                }),
                                convention,
                            },
                        );
                    }
                    let (frame_rate, frame_rate_proven) =
                        if container == "dv" && params.id() == ffmpeg::codec::Id::DVVIDEO {
                            raw_dv_frame_rate(path, &container, &params)
                                .map(map_rational)
                                .unwrap_or((Rational::new(0, 1), false))
                        } else {
                            map_frame_rate_evidence(stream.avg_frame_rate(), decoder.frame_rate())
                        };
                    video_streams.push(VideoStreamInfo {
                        index: stream.index() as u32,
                        codec: map_video_codec_with_profile(
                            params.id(),
                            // SAFETY: `decoder` owns a live AVCodecContext for
                            // this scope; reading the integer profile field does
                            // not mutate or outlive that context.
                            unsafe { (*decoder.as_ptr()).profile },
                        ),
                        duration: stream_duration,
                        exact_duration: stream_exact_duration,
                        codec_profile: map_video_codec_profile(decoder.profile()),
                        width,
                        height,
                        picture,
                        frame_rate,
                        frame_rate_proven,
                        source_timecode: None,
                        production: Default::default(),
                        pixel_format,
                        pixel_format_proven,
                        color_range,
                        color_interpretation,
                        color_metadata: Some(raw_color_metadata),
                        color_metadata_hints,
                        hdr_metadata,
                        bit_depth,
                        has_alpha,
                        avg_bitrate: 0,
                        total_frames: if stream.frames() > 0 {
                            Some(stream.frames() as u64)
                        } else {
                            None
                        },
                        camera_raw: camera_raw.clone().map(Box::new),
                    });
                    continue;
                }

                let (frame_rate, frame_rate_proven) = map_rational(stream.avg_frame_rate());
                let total_frames = if stream.frames() > 0 {
                    Some(stream.frames() as u64)
                } else {
                    None
                };

                video_streams.push(VideoStreamInfo {
                    index: stream.index() as u32,
                    codec: map_video_codec_with_profile(
                        params.id(),
                        // SAFETY: `params` owns a live AVCodecParameters for
                        // this stream; the profile field is read synchronously.
                        unsafe { (*params.as_ptr()).profile },
                    ),
                    duration: stream_duration,
                    exact_duration: stream_exact_duration,
                    codec_profile: VideoCodecProfile::Unknown,
                    width,
                    height,
                    picture,
                    frame_rate,
                    frame_rate_proven,
                    source_timecode: None,
                    production: Default::default(),
                    pixel_format,
                    pixel_format_proven,
                    color_range: DecodedVideoRange::Unknown,
                    color_interpretation: DetectedColorInterpretation::decoder_unavailable(),
                    color_metadata: None,
                    color_metadata_hints,
                    hdr_metadata,
                    bit_depth,
                    has_alpha,
                    avg_bitrate: 0,
                    total_frames,
                    camera_raw: camera_raw.clone().map(Box::new),
                });
            }
            ffmpeg::media::Type::Audio => {
                let stream_duration =
                    duration_from_stream_ticks(stream.duration(), stream.time_base());
                let mut sample_rate = 0u32;
                let mut channels = 0u8;
                let mut channel_layout = ChannelLayout::Unspecified(0);
                // SAFETY: `params` owns the stream's live AVCodecParameters.
                // Valid source precision takes precedence over the decoder's
                // storage format (for example PCM24 stored in an S32 sample).
                let bit_depth = unsafe {
                    let raw_bits = (*params.as_ptr()).bits_per_raw_sample;
                    let bits = if raw_bits > 0 {
                        raw_bits
                    } else {
                        ffmpeg::ffi::av_get_bits_per_sample((*params.as_ptr()).codec_id)
                    };
                    u16::try_from(bits).unwrap_or(0)
                };

                if let Ok(context) =
                    ffmpeg::codec::context::Context::from_parameters(params.clone())
                    && let Ok(decoder) = context.decoder().audio()
                {
                    sample_rate = decoder.rate();
                    channels = decoder.channels() as u8;
                    channel_layout = map_channel_layout(decoder.channel_layout(), channels);
                }

                let metadata = stream.metadata();
                let language = normalized_stream_metadata(metadata_value(&metadata, "language"));
                let title = normalized_stream_metadata(metadata_value(&metadata, "title"));
                let stream_id = (stream.id() >= 0).then_some(stream.id());
                let is_default =
                    stream.disposition().contains(ffmpeg::format::stream::Disposition::DEFAULT);

                audio_streams.push(AudioStreamInfo {
                    index: stream.index() as u32,
                    stream_id,
                    language,
                    title,
                    is_default,
                    codec: map_audio_codec(params.id()),
                    duration: stream_duration,
                    sample_rate,
                    channels,
                    channel_layout,
                    bit_depth,
                    avg_bitrate: 0,
                    source_timecode: None,
                });
            }
            _ => {}
        }
    }

    if is_picture_file_extension(path) {
        for video in &mut video_streams {
            if video.total_frames.is_some() {
                continue;
            }
            match probe_exactly_one_video_frame(path, video.index) {
                Ok(true) => video.total_frames = Some(1),
                Ok(false) => {}
                Err(reason) => {
                    tracing::warn!(
                            "[media-probe] picture frame-count evidence unavailable: path={:?} stream={} reason={}",
                            path,
                            video.index,
                            reason
                        );
                }
            }
        }
    }

    let hdr_streams = video_streams
        .iter()
        .filter(|video| video_stream_needs_frame_hdr_probe(video))
        .map(|video| video.index)
        .collect::<Vec<_>>();
    for (stream_index, result) in probe_first_frames_hdr_metadata(&mut input, &hdr_streams) {
        match result {
            Ok(frame_metadata) => {
                if let Some(video) =
                    video_streams.iter_mut().find(|video| video.index == stream_index)
                {
                    merge_hdr_metadata(&mut video.hdr_metadata, frame_metadata);
                }
            }
            Err(reason) => {
                tracing::warn!(
                    "[media-probe] first-frame HDR metadata unavailable: path={:?} stream={} reason={}",
                    path,
                    stream_index,
                    reason
                );
            }
        }
    }

    capture_video_source_metadata(&input, &mut video_streams);
    if container == "wav"
        && let [audio] = audio_streams.as_mut_slice()
        && audio.sample_rate > 0
    {
        audio.source_timecode = crate::wave_timecode::read(path);
    }
    let info = MediaProbeSnapshot {
        duration,
        file_size,
        container,
        has_video: !video_streams.is_empty(),
        has_audio: !audio_streams.is_empty(),
        video_streams,
        audio_streams,
    };

    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    if elapsed_ms >= media_probe_slow_threshold_ms() {
        tracing::warn!(
            "[media-probe] slow probe: {}ms path={:?} has_video={} has_audio={} streams(v/a)={}/{}",
            elapsed_ms,
            path,
            info.has_video,
            info.has_audio,
            info.video_streams.len(),
            info.audio_streams.len(),
        );
    } else {
        tracing::info!("[media-probe] done: {}ms path={:?}", elapsed_ms, path);
    }

    Ok(info)
}

fn capture_video_source_metadata(
    input: &ffmpeg::format::context::Input,
    videos: &mut [VideoStreamInfo],
) {
    let container = input.metadata();
    let single = videos.len() == 1;
    for video in videos {
        let Some(stream) = input.stream(video.index as usize) else {
            continue;
        };
        let metadata = stream.metadata();
        let field = |keys: &[&str]| {
            let read =
                |tags: &ffmpeg::DictionaryRef<'_>| production_label(metadata_entries(tags), keys);
            // Only a genuinely absent stream tag can inherit the container.
            // Conflicting or invalid local evidence must stay unresolved.
            match read(&metadata) {
                Ok(None) if single => read(&container).ok().flatten(),
                local => local.ok().flatten(),
            }
        };
        video.production = mondrian_core::VideoProductionMetadata {
            reel: field(&["reel_name", "reel", "tape_name"]),
            scene: field(&["scene", "scene_number"]),
            shot: field(&["shot", "shot_number"]),
            take: field(&["take", "take_number"]),
            camera: field(&["camera_id", "camera_name"]),
            keywords: field(&["keywords", "com.apple.quicktime.keywords"]),
        };
        if video.frame_rate_proven {
            video.source_timecode = field(&["timecode", "time_code"])
                .and_then(|label| parse_source_timecode(video.frame_rate, label.as_str()));
        }
    }
}

fn production_label<'a>(
    entries: impl Iterator<Item = (&'a str, &'a str)>,
    keys: &[&str],
) -> Result<Option<mondrian_core::ProductionLabel>, &'static str> {
    let mut result = None;
    for (key, value) in entries {
        if !keys.iter().any(|candidate| key.eq_ignore_ascii_case(candidate)) {
            continue;
        }
        if value.len() > 1024 {
            return Err("oversized production metadata");
        }
        let label = mondrian_core::ProductionLabel::try_from(value.to_owned())?;
        if result.as_ref().is_some_and(|previous| previous != &label) {
            return Err("ambiguous production metadata");
        }
        result = Some(label);
    }
    Ok(result)
}

fn parse_source_timecode(rate: Rational, label: &str) -> Option<SmpteTimecodeReference> {
    let label = label.trim();
    let mode = if label.contains(';') {
        SmpteCountingMode::DropFrame
    } else {
        SmpteCountingMode::NonDropFrame
    };
    SmpteTimecodeReference::parse_start(rate, mode, label).ok()
}

#[cfg(test)]
fn detect_color_space(
    primaries: ffmpeg::util::color::Primaries,
    transfer: ffmpeg::util::color::TransferCharacteristic,
    matrix: ffmpeg::util::color::Space,
) -> DetectedColorInterpretation {
    let metadata = capture_color_metadata(primaries, transfer, matrix);
    let pixel_format = if matrix == ffmpeg::util::color::Space::RGB {
        PixelFormat::Rgb24
    } else {
        PixelFormat::Yuv420p
    };
    detect_color_space_from_metadata(
        &metadata,
        &[],
        None,
        Some(ProvenVideoSampling {
            pixel_format,
            bit_depth: pixel_format.bit_depth(),
            has_alpha: pixel_format.has_alpha(),
        }),
    )
}

fn detect_color_space_from_metadata(
    metadata: &VideoColorMetadata,
    metadata_hints: &[VideoColorMetadataHint],
    icc_profile: Option<&IccColorProfileHint>,
    sampling: Option<ProvenVideoSampling>,
) -> DetectedColorInterpretation {
    let mut canonical_metadata_hints = metadata_hints.to_vec();
    canonical_metadata_hints.sort_by(metadata_hint_diagnostic_order);
    let metadata_hints = canonical_metadata_hints.as_slice();
    let exact_cicp = metadata.exact_cicp_candidate_for_sampling(sampling);
    let hinted_cicp = ColorSpace::from_ffmpeg_tag_hints(
        metadata.primaries.name.as_deref(),
        metadata.transfer.name.as_deref(),
        metadata.matrix.name.as_deref(),
    );
    let cicp_color_space = exact_cicp.or(hinted_cicp);
    let unresolved_cicp = UnresolvedCicpMetadata::from_metadata(metadata);

    let declaration_resolution = resolve_video_color_metadata_declarations(metadata_hints);
    if let VideoColorMetadataDeclarationResolution::Conflicting { scope } = declaration_resolution {
        let Some((selected_index, selected_hint)) = metadata_hints
            .iter()
            .enumerate()
            .filter(|(_, hint)| hint.scope == scope && hint.is_executable_declaration())
            .min_by(|(_, left), (_, right)| metadata_hint_diagnostic_order(left, right))
        else {
            return unresolved_color_interpretation(
                metadata,
                metadata_hints,
                icc_profile,
                unresolved_cicp,
            );
        };
        let color_space = selected_hint.detected_color_space;
        let mut ignored = metadata_hints
            .iter()
            .enumerate()
            .filter(|(index, hint)| {
                *index != selected_index && hint.detected_color_space != color_space
            })
            .map(|(_, hint)| hint.clone())
            .collect::<Vec<_>>();
        ignored.sort_by(metadata_hint_diagnostic_order);
        let mut interpretation = DetectedColorInterpretation {
            candidate_color_space: Some(color_space),
            confidence: VideoColorInterpretationConfidence::Medium,
            source: VideoColorSpaceSource::Metadata,
            method: VideoColorDetectionMethod::MetadataHint,
            evidence: metadata_hints.iter().map(metadata_hint_evidence).collect(),
            warnings: vec![VideoColorInterpretationWarning::MultipleMetadataHints {
                selected: selected_hint.clone(),
                ignored,
            }],
            user_overridable: true,
        };
        append_icc_profile_evidence_and_warnings(
            &mut interpretation,
            icc_profile,
            cicp_color_space,
        );
        if cicp_color_space.is_none() && unresolved_cicp == UnresolvedCicpMetadata::Unsupported {
            unresolved_cicp.append_evidence(&mut interpretation.evidence, metadata);
            interpretation.warnings.push(unresolved_cicp.warning());
        }
        return interpretation;
    }

    if let VideoColorMetadataDeclarationResolution::Unique { scope, color_space } =
        declaration_resolution
    {
        let Some((selected_index, selected_hint)) = metadata_hints
            .iter()
            .enumerate()
            .filter(|(_, hint)| {
                hint.scope == scope
                    && hint.detected_color_space == color_space
                    && hint.is_executable_declaration()
            })
            .min_by(|(_, left), (_, right)| metadata_hint_diagnostic_order(left, right))
        else {
            return unresolved_color_interpretation(
                metadata,
                metadata_hints,
                icc_profile,
                unresolved_cicp,
            );
        };
        let color_space = selected_hint.detected_color_space;
        let mut interpretation = DetectedColorInterpretation {
            candidate_color_space: Some(color_space),
            confidence: VideoColorInterpretationConfidence::High,
            source: VideoColorSpaceSource::Metadata,
            method: VideoColorDetectionMethod::MetadataHint,
            evidence: metadata_hints.iter().map(metadata_hint_evidence).collect(),
            warnings: Vec::new(),
            user_overridable: true,
        };
        append_icc_profile_evidence_and_warnings(
            &mut interpretation,
            icc_profile,
            cicp_color_space,
        );
        let mut conflicting_hints = metadata_hints
            .iter()
            .enumerate()
            .filter(|(index, hint)| {
                *index != selected_index && hint.detected_color_space != color_space
            })
            .map(|(_, hint)| hint.clone())
            .collect::<Vec<_>>();
        conflicting_hints.sort_by(metadata_hint_diagnostic_order);
        if !conflicting_hints.is_empty() {
            interpretation
                .warnings
                .push(VideoColorInterpretationWarning::MultipleMetadataHints {
                    selected: selected_hint.clone(),
                    ignored: conflicting_hints,
                });
        }
        if let Some(cicp_color_space) = cicp_color_space.filter(|cicp| *cicp != color_space) {
            interpretation.warnings.push(
                VideoColorInterpretationWarning::MetadataHintOverridesCicpTags {
                    selected: selected_hint.clone(),
                    cicp_color_space,
                    cicp_metadata: metadata.clone(),
                },
            );
        }
        if cicp_color_space.is_none() && unresolved_cicp == UnresolvedCicpMetadata::Unsupported {
            unresolved_cicp.append_evidence(&mut interpretation.evidence, metadata);
            interpretation.warnings.push(unresolved_cicp.warning());
        }
        return interpretation;
    }

    if let Some(color_space) = exact_cicp {
        let mut evidence = vec![VideoColorInterpretationEvidence::ExactCicpTags {
            primaries: metadata.primaries.clone(),
            transfer: metadata.transfer.clone(),
            matrix: metadata.matrix.clone(),
            detected_color_space: color_space,
        }];
        evidence.extend(metadata_hints.iter().map(metadata_hint_evidence));
        let mut interpretation = DetectedColorInterpretation {
            candidate_color_space: Some(color_space),
            confidence: VideoColorInterpretationConfidence::High,
            source: VideoColorSpaceSource::Metadata,
            method: VideoColorDetectionMethod::CicpTags,
            evidence,
            warnings: Vec::new(),
            user_overridable: true,
        };
        append_icc_profile_evidence_and_warnings(
            &mut interpretation,
            icc_profile,
            Some(color_space),
        );
        if let Some(warning) = lower_priority_metadata_hints_warning(
            metadata_hints,
            VideoColorDetectionMethod::CicpTags,
            color_space,
        ) {
            interpretation.warnings.push(warning);
        }
        return interpretation;
    }

    if let Some(color_space) = hinted_cicp {
        let mut evidence = vec![VideoColorInterpretationEvidence::PartialCicpTags {
            primaries: metadata.primaries.clone(),
            transfer: metadata.transfer.clone(),
            matrix: metadata.matrix.clone(),
            detected_color_space: color_space,
        }];
        evidence.extend(metadata_hints.iter().map(metadata_hint_evidence));
        let mut interpretation = DetectedColorInterpretation {
            candidate_color_space: Some(color_space),
            confidence: VideoColorInterpretationConfidence::Medium,
            source: VideoColorSpaceSource::Metadata,
            method: VideoColorDetectionMethod::CicpTags,
            evidence,
            warnings: vec![VideoColorInterpretationWarning::PartialCicpTags {
                detected_color_space: color_space,
            }],
            user_overridable: true,
        };
        append_icc_profile_evidence_and_warnings(
            &mut interpretation,
            icc_profile,
            Some(color_space),
        );
        if let Some(warning) = lower_priority_metadata_hints_warning(
            metadata_hints,
            VideoColorDetectionMethod::CicpTags,
            color_space,
        ) {
            interpretation.warnings.push(warning);
        }
        return interpretation;
    }

    if let Some(icc_profile) = icc_profile {
        if let Some(color_space) = icc_profile.mapping.color_space() {
            let mut evidence = vec![VideoColorInterpretationEvidence::IccProfile {
                mapped_color_space: Some(color_space),
                profile_name: icc_profile.profile_name.clone(),
            }];
            unresolved_cicp.append_evidence(&mut evidence, metadata);
            evidence.extend(metadata_hints.iter().map(metadata_hint_evidence));
            let mut interpretation = DetectedColorInterpretation {
                candidate_color_space: Some(color_space),
                confidence: VideoColorInterpretationConfidence::Medium,
                source: VideoColorSpaceSource::Metadata,
                method: VideoColorDetectionMethod::IccProfile,
                evidence,
                warnings: vec![unresolved_cicp.warning()],
                user_overridable: true,
            };
            if let Some(warning) = lower_priority_metadata_hints_warning(
                metadata_hints,
                VideoColorDetectionMethod::IccProfile,
                color_space,
            ) {
                interpretation.warnings.push(warning);
            }
            return interpretation;
        }
        if metadata_hints.is_empty() {
            let mut evidence = vec![icc_profile_evidence(icc_profile)];
            unresolved_cicp.append_evidence(&mut evidence, metadata);
            let mut interpretation = DetectedColorInterpretation {
                candidate_color_space: None,
                confidence: VideoColorInterpretationConfidence::None,
                source: unresolved_cicp.source(),
                method: unresolved_cicp.method(),
                evidence,
                warnings: vec![unresolved_cicp.warning()],
                user_overridable: true,
            };
            append_unmapped_icc_warning(&mut interpretation, icc_profile);
            return interpretation;
        }
    }

    if let Some((_, selected_hint)) = metadata_hints
        .iter()
        .enumerate()
        .min_by_key(|(index, hint)| (metadata_hint_scope_priority(hint.scope), *index))
    {
        return descriptive_metadata_hint_interpretation(
            selected_hint,
            metadata_hints,
            icc_profile,
            metadata,
            unresolved_cicp,
        );
    }

    unresolved_color_interpretation(metadata, metadata_hints, icc_profile, unresolved_cicp)
}

fn metadata_hint_diagnostic_order(
    left: &VideoColorMetadataHint,
    right: &VideoColorMetadataHint,
) -> std::cmp::Ordering {
    metadata_hint_scope_priority(left.scope)
        .cmp(&metadata_hint_scope_priority(right.scope))
        .then_with(|| left.key.cmp(&right.key))
        .then_with(|| left.value.cmp(&right.value))
        .then_with(|| (left.detected_color_space as u8).cmp(&(right.detected_color_space as u8)))
}

fn unresolved_color_interpretation(
    metadata: &VideoColorMetadata,
    metadata_hints: &[VideoColorMetadataHint],
    icc_profile: Option<&IccColorProfileHint>,
    unresolved_cicp: UnresolvedCicpMetadata,
) -> DetectedColorInterpretation {
    let mut evidence = metadata_hints.iter().map(metadata_hint_evidence).collect::<Vec<_>>();
    unresolved_cicp.append_evidence(&mut evidence, metadata);
    let mut interpretation = DetectedColorInterpretation {
        candidate_color_space: None,
        confidence: VideoColorInterpretationConfidence::None,
        source: unresolved_cicp.source(),
        method: unresolved_cicp.method(),
        evidence,
        warnings: vec![unresolved_cicp.warning()],
        user_overridable: true,
    };
    append_icc_profile_evidence_and_warnings(&mut interpretation, icc_profile, None);
    interpretation
}

fn descriptive_metadata_hint_interpretation(
    selected_hint: &VideoColorMetadataHint,
    metadata_hints: &[VideoColorMetadataHint],
    icc_profile: Option<&IccColorProfileHint>,
    metadata: &VideoColorMetadata,
    unresolved_cicp: UnresolvedCicpMetadata,
) -> DetectedColorInterpretation {
    let mut evidence = metadata_hints.iter().map(metadata_hint_evidence).collect::<Vec<_>>();
    unresolved_cicp.append_evidence(&mut evidence, metadata);
    let mut interpretation = DetectedColorInterpretation {
        candidate_color_space: Some(selected_hint.detected_color_space),
        confidence: VideoColorInterpretationConfidence::Low,
        source: VideoColorSpaceSource::Metadata,
        method: VideoColorDetectionMethod::MetadataHint,
        evidence,
        warnings: vec![
            VideoColorInterpretationWarning::DescriptiveMetadataHintInference {
                selected: selected_hint.clone(),
            },
            unresolved_cicp.warning(),
        ],
        user_overridable: true,
    };
    let conflicting_hints = metadata_hints
        .iter()
        .filter(|hint| {
            !std::ptr::eq(*hint, selected_hint)
                && hint.detected_color_space != selected_hint.detected_color_space
        })
        .cloned()
        .collect::<Vec<_>>();
    if !conflicting_hints.is_empty() {
        interpretation
            .warnings
            .push(VideoColorInterpretationWarning::MultipleMetadataHints {
                selected: selected_hint.clone(),
                ignored: conflicting_hints,
            });
    }
    append_icc_profile_evidence_and_warnings(
        &mut interpretation,
        icc_profile,
        Some(selected_hint.detected_color_space),
    );
    interpretation
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnresolvedCicpMetadata {
    Missing,
    Unsupported,
}

impl UnresolvedCicpMetadata {
    fn from_metadata(metadata: &VideoColorMetadata) -> Self {
        if metadata.primaries.specified || metadata.transfer.specified || metadata.matrix.specified
        {
            Self::Unsupported
        } else {
            Self::Missing
        }
    }

    fn source(self) -> VideoColorSpaceSource {
        match self {
            Self::Missing => VideoColorSpaceSource::MissingMetadata,
            Self::Unsupported => VideoColorSpaceSource::UnsupportedMetadata,
        }
    }

    fn method(self) -> VideoColorDetectionMethod {
        match self {
            Self::Missing => VideoColorDetectionMethod::MissingMetadata,
            Self::Unsupported => VideoColorDetectionMethod::UnsupportedCicpTags,
        }
    }

    fn warning(self) -> VideoColorInterpretationWarning {
        match self {
            Self::Missing => VideoColorInterpretationWarning::MissingCicpTags,
            Self::Unsupported => VideoColorInterpretationWarning::UnsupportedCicpTags,
        }
    }

    fn append_evidence(
        self,
        evidence: &mut Vec<VideoColorInterpretationEvidence>,
        metadata: &VideoColorMetadata,
    ) {
        if self == Self::Unsupported {
            evidence.push(VideoColorInterpretationEvidence::UnsupportedCicpTags {
                primaries: metadata.primaries.clone(),
                transfer: metadata.transfer.clone(),
                matrix: metadata.matrix.clone(),
            });
        }
    }
}

/// Interpret structured video color metadata without applying project policy.
///
/// This entry point is shared by decoder integrations that already captured
/// CICP tags, proven physical sampling when available, and acquisition metadata
/// hints. Missing or unproven facts remain unresolved; the timeline's
/// missing-metadata policy owns any later assumption.
pub fn interpret_video_color_metadata(
    metadata: &VideoColorMetadata,
    sampling: Option<ProvenVideoSampling>,
    metadata_hints: &[VideoColorMetadataHint],
) -> DetectedColorInterpretation {
    detect_color_space_from_metadata(metadata, metadata_hints, None, sampling)
}

fn append_icc_profile_evidence_and_warnings(
    interpretation: &mut DetectedColorInterpretation,
    icc_profile: Option<&IccColorProfileHint>,
    selected_color_space: Option<ColorSpace>,
) {
    let Some(icc_profile) = icc_profile else {
        return;
    };
    interpretation.evidence.push(icc_profile_evidence(icc_profile));
    let Some(icc_color_space) = icc_profile.mapping.color_space() else {
        append_unmapped_icc_warning(interpretation, icc_profile);
        return;
    };
    if let Some(selected_color_space) =
        selected_color_space.filter(|space| *space != icc_color_space)
    {
        interpretation.warnings.push(VideoColorInterpretationWarning::IccCicpMismatch {
            icc_color_space,
            cicp_color_space: selected_color_space,
        });
    }
}

fn icc_profile_evidence(icc_profile: &IccColorProfileHint) -> VideoColorInterpretationEvidence {
    VideoColorInterpretationEvidence::IccProfile {
        mapped_color_space: icc_profile.mapping.color_space(),
        profile_name: icc_profile.profile_name.clone(),
    }
}

fn append_unmapped_icc_warning(
    interpretation: &mut DetectedColorInterpretation,
    icc_profile: &IccColorProfileHint,
) {
    let mondrian_core::icc::IccColorSpaceMapping::Unmapped { reason, .. } = &icc_profile.mapping
    else {
        return;
    };
    interpretation
        .warnings
        .push(VideoColorInterpretationWarning::IccProfileUnmapped {
            profile_name: icc_profile.profile_name.clone(),
            reason: reason.clone(),
        });
}

fn metadata_hint_evidence(hint: &VideoColorMetadataHint) -> VideoColorInterpretationEvidence {
    VideoColorInterpretationEvidence::MetadataHint {
        scope: hint.scope,
        key: hint.key.clone(),
        value: hint.value.clone(),
        detected_color_space: hint.detected_color_space,
        authority: hint.authority,
    }
}

fn lower_priority_metadata_hints_warning(
    metadata_hints: &[VideoColorMetadataHint],
    selected_method: VideoColorDetectionMethod,
    selected_color_space: ColorSpace,
) -> Option<VideoColorInterpretationWarning> {
    let ignored = metadata_hints
        .iter()
        .filter(|hint| hint.detected_color_space != selected_color_space)
        .cloned()
        .collect::<Vec<_>>();
    (!ignored.is_empty()).then_some(
        VideoColorInterpretationWarning::LowerPriorityMetadataHints {
            selected_method,
            selected_color_space,
            ignored,
        },
    )
}

fn metadata_hint_scope_priority(scope: VideoColorMetadataHintScope) -> u8 {
    match scope {
        VideoColorMetadataHintScope::Stream => 0,
        VideoColorMetadataHintScope::Container => 1,
        VideoColorMetadataHintScope::FileName => 2,
    }
}

fn collect_color_metadata_hints(
    scope: VideoColorMetadataHintScope,
    metadata: &ffmpeg::DictionaryRef<'_>,
) -> Vec<VideoColorMetadataHint> {
    metadata_entries(metadata)
        .filter_map(|(key, value)| parse_video_color_metadata_hint(scope, key, value))
        .collect()
}

// FFmpeg dictionaries contain arbitrary C bytes. ffmpeg-next's get/iter use
// from_utf8_unchecked, which is unsound for legacy container metadata. Borrow
// entries from the unchanged dictionary and validate both strings here. An
// invalid field supplies no color, orientation or audio-label evidence.
fn metadata_entries<'a>(
    metadata: &'a ffmpeg::DictionaryRef<'_>,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    let mut previous = std::ptr::null();
    std::iter::from_fn(move || loop {
        // SAFETY: the shared dictionary borrow remains live and unmodified for
        // the iterator lifetime. FFmpeg owns the entries and terminated C
        // strings; previous is null or an entry from this same dictionary.
        let entry = unsafe { ffmpeg::ffi::av_dict_iterate(metadata.as_ptr(), previous) };
        if entry.is_null() {
            return None;
        }
        previous = entry;
        let (key, value) = unsafe {
            (
                std::ffi::CStr::from_ptr((*entry).key).to_bytes(),
                std::ffi::CStr::from_ptr((*entry).value).to_bytes(),
            )
        };
        match (std::str::from_utf8(key), std::str::from_utf8(value)) {
            (Ok(key), Ok(value)) => return Some((key, value)),
            (key, _) => tracing::warn!(
                metadata_key = key.ok(),
                "ignoring non-UTF8 metadata field; no interpretation evidence admitted"
            ),
        }
    })
}

fn metadata_value<'a>(metadata: &'a ffmpeg::DictionaryRef<'_>, key: &str) -> Option<&'a str> {
    metadata_entries(metadata)
        .find_map(|(candidate, value)| candidate.eq_ignore_ascii_case(key).then_some(value))
}

/// Parse one container, stream, or file-name field as a complete color-space hint.
///
/// Ambiguous curve-only or gamut-only text remains unresolved because a
/// professional acquisition identity requires both transfer and primaries.
pub fn parse_video_color_metadata_hint(
    scope: VideoColorMetadataHintScope,
    key: &str,
    value: &str,
) -> Option<VideoColorMetadataHint> {
    let haystack = normalize_metadata_hint_text(&format!("{key} {value}"));
    let detected_color_space = if contains_any(&haystack, &["aces20651", "aces2065ap0"]) {
        Some(ColorSpace::Aces2065_1)
    } else if contains_any(&haystack, &["acescct", "acescctap1"]) {
        Some(ColorSpace::AcesCct)
    } else if contains_any(&haystack, &["acescg", "acescgap1"]) {
        Some(ColorSpace::AcesCg)
    } else if contains_any(&haystack, &["linearrec2020", "linrec2020"]) {
        Some(ColorSpace::LinearRec2020)
    } else if contains_any(&haystack, &["linearrec709", "linrec709", "linearsrgb"]) {
        Some(ColorSpace::LinearRec709)
    } else if contains_any(&haystack, &["linearp3d65", "linp3d65"]) {
        Some(ColorSpace::LinearP3D65)
    } else if contains_any(&haystack, &["slog2sgamut", "sonyslog2sgamut"]) {
        Some(ColorSpace::SonySLog2SGamut)
    } else if contains_any(&haystack, &["applelog", "applelogprofile"]) {
        Some(ColorSpace::AppleLogBt2020)
    } else if contains_any(&haystack, &["slog3sgamut3cine", "sonyslog3sgamut3cine"]) {
        Some(ColorSpace::SonySLog3SGamut3Cine)
    } else if contains_any(&haystack, &["slog3sgamut3", "sonyslog3sgamut3"]) {
        Some(ColorSpace::SonySLog3SGamut3)
    } else if contains_any(&haystack, &["arrilogc4", "logc4widegamut4", "logc4awg4"]) {
        Some(ColorSpace::ArriLogC4WideGamut4)
    } else if contains_any(
        &haystack,
        &["arrilogc3", "logc3widegamut3", "logc3awg3", "logc3ei800"],
    ) {
        Some(ColorSpace::ArriLogC3WideGamut3)
    } else if contains_any(&haystack, &["canonlog2cinemagamut", "clog2cinemagamut"]) {
        Some(ColorSpace::CanonLog2CinemaGamutD55)
    } else if contains_any(&haystack, &["canonlog3cinemagamut", "clog3cinemagamut"]) {
        Some(ColorSpace::CanonLog3CinemaGamutD55)
    } else if contains_any(&haystack, &["vlogvgamut", "panasonicvlogvgamut"]) {
        Some(ColorSpace::PanasonicVLogVGamut)
    } else if contains_any(&haystack, &["log3g10redwidegamutrgb", "redlog3g10rwg"]) {
        Some(ColorSpace::RedLog3G10WideGamutRgb)
    } else if contains_any(
        &haystack,
        &["bmdfilmwidegamutgen5", "blackmagicfilmwidegamutgen5"],
    ) {
        Some(ColorSpace::BlackmagicFilmWideGamutGen5)
    } else if contains_any(&haystack, &["dlogdgamut", "djidlogdgamut"]) {
        Some(ColorSpace::DjiDLogDGamut)
    } else if contains_any(
        &haystack,
        &["davinciintermediatewidegamut", "davinciintermediatedwg"],
    ) {
        Some(ColorSpace::DavinciIntermediateWideGamut)
    } else {
        None
    }?;

    Some(VideoColorMetadataHint {
        scope,
        key: key.to_string(),
        value: value.to_string(),
        detected_color_space,
        authority: metadata_hint_authority(scope, key),
    })
}

fn metadata_hint_authority(
    scope: VideoColorMetadataHintScope,
    key: &str,
) -> VideoColorMetadataHintAuthority {
    let declaration = if key.eq_ignore_ascii_case("com.sony.colorProfile") {
        Some(VideoColorMetadataDeclaration::SonyColorProfile)
    } else if key.eq_ignore_ascii_case("com.apple.proapps.cameraLog") {
        Some(VideoColorMetadataDeclaration::AppleProAppsCameraLog)
    } else {
        None
    };

    match (scope, declaration) {
        (
            VideoColorMetadataHintScope::Container | VideoColorMetadataHintScope::Stream,
            Some(declaration),
        ) => VideoColorMetadataHintAuthority::SourceDeclaration(declaration),
        _ => VideoColorMetadataHintAuthority::DiagnosticSuggestion,
    }
}

fn normalize_metadata_hint_text(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn collect_hdr_metadata_summaries(
    stream: &ffmpeg::format::stream::Stream<'_>,
) -> Vec<VideoHdrMetadataSummary> {
    stream
        .side_data()
        .filter_map(|side_data| {
            let side_data_kind = side_data.kind();
            map_hdr_side_data_kind(side_data_kind).map(|kind| VideoHdrMetadataSummary {
                kind,
                payload_size: side_data.data().len(),
                payload: parse_hdr_metadata_payload(side_data_kind, side_data.data()),
            })
        })
        .collect()
}

fn picture_stream_metadata(
    stream: &ffmpeg::format::stream::Stream<'_>,
    parameters: &ffmpeg::codec::Parameters,
) -> PictureStreamMetadata {
    // SAFETY: Parameters owns a valid AVCodecParameters for this shared borrow.
    let raw = unsafe { &*parameters.as_ptr() };
    let sample_aspect_ratio = u32::try_from(raw.sample_aspect_ratio.num)
        .ok()
        .zip(u32::try_from(raw.sample_aspect_ratio.den).ok())
        .and_then(|(numerator, denominator)| SampleAspectRatio::new(numerator, denominator));
    let field_transport_order = picture_field_transport_order(raw.field_order);
    let field_order = match raw.field_order {
        ffmpeg::ffi::AVFieldOrder::AV_FIELD_PROGRESSIVE => Some(FieldOrder::Progressive),
        _ => field_transport_order.map(PictureFieldTransportOrder::display_field_order),
    };
    let orientation = stream
        .side_data()
        .find(|side_data| side_data.kind() == ffmpeg::codec::packet::side_data::Type::DisplayMatrix)
        .map(|side_data| picture_orientation_from_display_matrix(side_data.data()))
        .unwrap_or_else(|| {
            picture_orientation_from_legacy_metadata(metadata_value(&stream.metadata(), "rotate"))
        });
    PictureStreamMetadata {
        sample_aspect_ratio,
        field_order,
        field_transport_order,
        orientation,
    }
}

fn picture_field_transport_order(
    value: ffmpeg::ffi::AVFieldOrder,
) -> Option<PictureFieldTransportOrder> {
    use ffmpeg::ffi::AVFieldOrder::*;
    match value {
        AV_FIELD_TT => Some(PictureFieldTransportOrder::TopTop),
        AV_FIELD_BB => Some(PictureFieldTransportOrder::BottomBottom),
        AV_FIELD_TB => Some(PictureFieldTransportOrder::TopBottom),
        AV_FIELD_BT => Some(PictureFieldTransportOrder::BottomTop),
        AV_FIELD_UNKNOWN | AV_FIELD_PROGRESSIVE => None,
    }
}

fn picture_orientation_from_legacy_metadata(value: Option<&str>) -> PictureOrientation {
    let Some(rotation) = value.and_then(|value| value.trim().parse::<i32>().ok()) else {
        return PictureOrientation::Identity;
    };
    picture_orientation_from_clockwise_degrees(rotation)
}

fn picture_orientation_from_clockwise_degrees(degrees: i32) -> PictureOrientation {
    match degrees.rem_euclid(360) {
        0 => PictureOrientation::Identity,
        90 => PictureOrientation::RotateClockwise90,
        180 => PictureOrientation::Rotate180,
        270 => PictureOrientation::RotateClockwise270,
        _ => PictureOrientation::Unsupported,
    }
}

fn picture_orientation_from_display_matrix(bytes: &[u8]) -> PictureOrientation {
    const DISPLAY_MATRIX_BYTES: usize = 9 * std::mem::size_of::<i32>();
    if bytes.len() < DISPLAY_MATRIX_BYTES {
        return PictureOrientation::Unsupported;
    }
    let mut matrix = [0_i32; 9];
    for (destination, chunk) in matrix.iter_mut().zip(bytes.chunks_exact(4).take(9)) {
        *destination = i32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    // FFmpeg's row-vector display convention is:
    // p' = a*p + c*q + x, q' = b*p + d*q + y.
    let Some((a, b)) = cardinal_axis(matrix[0], matrix[1]) else {
        return PictureOrientation::Unsupported;
    };
    let Some((c, d)) = cardinal_axis(matrix[3], matrix[4]) else {
        return PictureOrientation::Unsupported;
    };
    match (a, c, b, d) {
        (1, 0, 0, 1) => PictureOrientation::Identity,
        (0, -1, 1, 0) => PictureOrientation::RotateClockwise90,
        (-1, 0, 0, -1) => PictureOrientation::Rotate180,
        (0, 1, -1, 0) => PictureOrientation::RotateClockwise270,
        (-1, 0, 0, 1) => PictureOrientation::MirrorHorizontal,
        (1, 0, 0, -1) => PictureOrientation::MirrorVertical,
        (0, 1, 1, 0) => PictureOrientation::Transpose,
        (0, -1, -1, 0) => PictureOrientation::Transverse,
        _ => PictureOrientation::Unsupported,
    }
}

fn cardinal_axis(horizontal: i32, vertical: i32) -> Option<(i8, i8)> {
    let horizontal_abs = i64::from(horizontal).abs();
    let vertical_abs = i64::from(vertical).abs();
    let major = horizontal_abs.max(vertical_abs);
    let minor = horizontal_abs.min(vertical_abs);
    if major == 0 || minor.saturating_mul(100) > major {
        return None;
    }
    if horizontal_abs > vertical_abs {
        Some((horizontal.signum() as i8, 0))
    } else {
        Some((0, vertical.signum() as i8))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PictureFrameDrain {
    NeedInput,
    EndOfStream,
    MultipleFrames,
}

fn drain_picture_probe_frames(
    decoder: &mut ffmpeg::decoder::Video,
    frame_count: &mut usize,
) -> Result<PictureFrameDrain, String> {
    loop {
        let mut decoded = ffmpeg::util::frame::video::Video::empty();
        match decoder.receive_frame(&mut decoded) {
            Ok(()) => {
                *frame_count = frame_count.saturating_add(1);
                if *frame_count >= 2 {
                    return Ok(PictureFrameDrain::MultipleFrames);
                }
            }
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                return Ok(PictureFrameDrain::NeedInput);
            }
            Err(ffmpeg::Error::Eof) => return Ok(PictureFrameDrain::EndOfStream),
            Err(error) => return Err(format!("receive picture frame: {error}")),
        }
    }
}

fn probe_exactly_one_video_frame(path: &Path, stream_index: u32) -> Result<bool, String> {
    const MAX_TARGET_PACKETS: usize = 512;

    let mut input =
        ffmpeg::format::input(path).map_err(|error| format!("open picture probe: {error}"))?;
    let parameters = input
        .streams()
        .find(|stream| stream.index() == stream_index as usize)
        .map(|stream| stream.parameters())
        .ok_or_else(|| format!("video stream {stream_index} is unavailable"))?;
    let context = ffmpeg::codec::context::Context::from_parameters(parameters)
        .map_err(|error| format!("create picture decoder context: {error}"))?;
    let mut decoder = context
        .decoder()
        .video()
        .map_err(|error| format!("open picture decoder: {error}"))?;
    let mut frame_count = 0usize;
    let mut packet_count = 0usize;

    for (stream, packet) in input.packets() {
        if stream.index() != stream_index as usize {
            continue;
        }
        packet_count = packet_count.saturating_add(1);
        if packet_count > MAX_TARGET_PACKETS {
            return Err(format!(
                "picture probe exceeded {MAX_TARGET_PACKETS} target packets"
            ));
        }
        decoder
            .send_packet(&packet)
            .map_err(|error| format!("send picture packet: {error}"))?;
        match drain_picture_probe_frames(&mut decoder, &mut frame_count)? {
            PictureFrameDrain::MultipleFrames => return Ok(false),
            PictureFrameDrain::EndOfStream => return Ok(frame_count == 1),
            PictureFrameDrain::NeedInput => {}
        }
    }

    decoder.send_eof().map_err(|error| format!("flush picture decoder: {error}"))?;
    match drain_picture_probe_frames(&mut decoder, &mut frame_count)? {
        PictureFrameDrain::MultipleFrames => Ok(false),
        PictureFrameDrain::EndOfStream => Ok(frame_count == 1),
        PictureFrameDrain::NeedInput => Err("picture decoder requested input after EOF".to_owned()),
    }
}

fn video_stream_needs_frame_hdr_probe(stream: &VideoStreamInfo) -> bool {
    stream.executable_color_space().is_some_and(ColorSpace::is_hdr)
        || stream.hdr_metadata.iter().any(|metadata| {
            matches!(
                metadata.kind,
                VideoHdrSideDataKind::DynamicHdr10Plus | VideoHdrSideDataKind::DolbyVisionConfig
            )
        })
}

#[derive(Debug, thiserror::Error)]
enum FrameHdrProbeError {
    #[error("video stream {0} is unavailable")]
    StreamUnavailable(u32),
    #[error("{stage} for HDR stream {stream_index}: {source}")]
    Decoder {
        stream_index: u32,
        stage: &'static str,
        source: ffmpeg::Error,
    },
    #[error("read first-frame HDR packet: {0}")]
    PacketRead(ffmpeg::Error),
    #[error("no decoded frame after {0} target packets")]
    PacketBudget(usize),
}

type FrameHdrProbeResult = Result<Vec<VideoHdrMetadataSummary>, FrameHdrProbeError>;

struct FirstFrameHdrProbe {
    stream_index: u32,
    state: FirstFrameHdrProbeState,
}

enum FirstFrameHdrProbeState {
    Pending {
        decoder: ffmpeg::decoder::Video,
        target_packets: usize,
    },
    Complete(FrameHdrProbeResult),
}

impl FirstFrameHdrProbe {
    fn new(input: &ffmpeg::format::context::Input, stream_index: u32) -> Self {
        let decoder =
            (|| {
                let parameters = input
                    .streams()
                    .find(|stream| stream.index() == stream_index as usize)
                    .map(|stream| stream.parameters())
                    .ok_or(FrameHdrProbeError::StreamUnavailable(stream_index))?;
                let context = ffmpeg::codec::context::Context::from_parameters(parameters)
                    .map_err(|source| FrameHdrProbeError::Decoder {
                        stream_index,
                        stage: "create first-frame decoder context",
                        source,
                    })?;
                context.decoder().video().map_err(|source| FrameHdrProbeError::Decoder {
                    stream_index,
                    stage: "open first-frame decoder",
                    source,
                })
            })();
        let state = match decoder {
            Ok(decoder) => FirstFrameHdrProbeState::Pending { decoder, target_packets: 0 },
            Err(error) => FirstFrameHdrProbeState::Complete(Err(error)),
        };
        Self { stream_index, state }
    }

    fn is_pending(&self) -> bool {
        matches!(self.state, FirstFrameHdrProbeState::Pending { .. })
    }

    fn send(&mut self, packet: Option<&ffmpeg::Packet>) {
        const MAX_VIDEO_PACKETS: usize = 512;
        let FirstFrameHdrProbeState::Pending { decoder, target_packets } = &mut self.state else {
            return;
        };
        let result = (|| {
            match packet {
                Some(packet) => {
                    *target_packets += 1;
                    decoder.send_packet(packet)
                }
                None => decoder.send_eof(),
            }
            .map_err(|source| FrameHdrProbeError::Decoder {
                stream_index: self.stream_index,
                stage: "send first-frame HDR input",
                source,
            })?;
            let mut decoded = ffmpeg::util::frame::video::Video::empty();
            match decoder.receive_frame(&mut decoded) {
                Ok(()) => Ok(Some(collect_frame_hdr_metadata_summaries(&decoded))),
                Err(ffmpeg::Error::Other { errno })
                    if packet.is_some() && errno == ffmpeg::error::EAGAIN =>
                {
                    if *target_packets >= MAX_VIDEO_PACKETS {
                        Err(FrameHdrProbeError::PacketBudget(MAX_VIDEO_PACKETS))
                    } else {
                        Ok(None)
                    }
                }
                Err(source) => Err(FrameHdrProbeError::Decoder {
                    stream_index: self.stream_index,
                    stage: "receive first HDR frame",
                    source,
                }),
            }
        })();
        match result {
            Ok(None) => {}
            Ok(Some(metadata)) => self.state = FirstFrameHdrProbeState::Complete(Ok(metadata)),
            Err(error) => self.state = FirstFrameHdrProbeState::Complete(Err(error)),
        }
    }
}

fn probe_first_frames_hdr_metadata(
    input: &mut ffmpeg::format::context::Input,
    stream_indices: &[u32],
) -> Vec<(
    u32,
    Result<Vec<VideoHdrMetadataSummary>, FrameHdrProbeError>,
)> {
    // Stream-info retains its probed packets on this same input. Consume that
    // original demux position once for all target streams; reopening or seeking
    // per stream both repeats discovery and can miss another stream's first frame.
    let mut probes = stream_indices
        .iter()
        .map(|&index| FirstFrameHdrProbe::new(input, index))
        .collect::<Vec<_>>();
    while probes.iter().any(FirstFrameHdrProbe::is_pending) {
        let mut packet = ffmpeg::Packet::empty();
        match packet.read(input) {
            Ok(()) => {
                if let Some(probe) =
                    probes.iter_mut().find(|probe| probe.stream_index as usize == packet.stream())
                {
                    probe.send(Some(&packet));
                }
            }
            Err(ffmpeg::Error::Eof) => {
                for probe in &mut probes {
                    probe.send(None);
                }
                break;
            }
            Err(source) => {
                for probe in &mut probes {
                    if probe.is_pending() {
                        probe.state = FirstFrameHdrProbeState::Complete(Err(
                            FrameHdrProbeError::PacketRead(source),
                        ));
                    }
                }
                break;
            }
        }
    }
    probes
        .into_iter()
        .map(|probe| {
            let result = match probe.state {
                FirstFrameHdrProbeState::Complete(result) => result,
                FirstFrameHdrProbeState::Pending { .. } => Err(FrameHdrProbeError::Decoder {
                    stream_index: probe.stream_index,
                    stage: "finish first-frame HDR probe",
                    source: ffmpeg::Error::Eof,
                }),
            };
            (probe.stream_index, result)
        })
        .collect()
}

fn collect_frame_hdr_metadata_summaries(
    frame: &ffmpeg::util::frame::video::Video,
) -> Vec<VideoHdrMetadataSummary> {
    use ffmpeg::util::frame::side_data::Type;

    [
        (
            Type::MasteringDisplayMetadata,
            VideoHdrSideDataKind::MasteringDisplayMetadata,
        ),
        (
            Type::ContentLightLevel,
            VideoHdrSideDataKind::ContentLightLevel,
        ),
        (
            Type::DYNAMIC_HDR_PLUS,
            VideoHdrSideDataKind::DynamicHdr10Plus,
        ),
    ]
    .into_iter()
    .filter_map(|(side_data_type, kind)| {
        let side_data = frame.side_data(side_data_type)?;
        Some(VideoHdrMetadataSummary {
            kind,
            payload_size: side_data.data().len(),
            payload: parse_hdr_metadata_payload_for_kind(kind, side_data.data()),
        })
    })
    .collect()
}

fn merge_hdr_metadata(
    stream_metadata: &mut Vec<VideoHdrMetadataSummary>,
    frame_metadata: Vec<VideoHdrMetadataSummary>,
) {
    for candidate in frame_metadata {
        if let Some(existing) =
            stream_metadata.iter_mut().find(|metadata| metadata.kind == candidate.kind)
        {
            if existing.payload.is_none() && candidate.payload.is_some() {
                *existing = candidate;
            }
        } else {
            stream_metadata.push(candidate);
        }
    }
}

fn icc_color_profile_hint(hdr_metadata: &[VideoHdrMetadataSummary]) -> Option<IccColorProfileHint> {
    hdr_metadata.iter().find_map(|summary| {
        let VideoHdrMetadataPayload::IccProfile(profile) = summary.payload.as_ref()? else {
            return None;
        };
        Some(IccColorProfileHint {
            mapping: profile.mapping.clone(),
            profile_name: Some(profile.name.clone()),
        })
    })
}

fn map_hdr_side_data_kind(
    kind: ffmpeg::codec::packet::side_data::Type,
) -> Option<VideoHdrSideDataKind> {
    use ffmpeg::codec::packet::side_data::Type;

    match kind {
        Type::MasteringDisplayMetadata => Some(VideoHdrSideDataKind::MasteringDisplayMetadata),
        Type::ContentLightLevel => Some(VideoHdrSideDataKind::ContentLightLevel),
        Type::DYNAMIC_HDR10_PLUS => Some(VideoHdrSideDataKind::DynamicHdr10Plus),
        Type::DOVI_CONF => Some(VideoHdrSideDataKind::DolbyVisionConfig),
        Type::ICC_PROFILE => Some(VideoHdrSideDataKind::IccProfile),
        _ => None,
    }
}

fn parse_hdr_metadata_payload(
    kind: ffmpeg::codec::packet::side_data::Type,
    data: &[u8],
) -> Option<VideoHdrMetadataPayload> {
    let summary_kind = map_hdr_side_data_kind(kind)?;
    if summary_kind == VideoHdrSideDataKind::IccProfile {
        return parse_icc_display_profile(data)
            .ok()
            .map(|profile| VideoIccProfileMetadata { name: profile.name, mapping: profile.mapping })
            .map(VideoHdrMetadataPayload::IccProfile);
    }
    parse_hdr_metadata_payload_for_kind(summary_kind, data)
}

fn parse_hdr_metadata_payload_for_kind(
    kind: VideoHdrSideDataKind,
    data: &[u8],
) -> Option<VideoHdrMetadataPayload> {
    match kind {
        VideoHdrSideDataKind::MasteringDisplayMetadata => {
            parse_mastering_display_payload(data).map(VideoHdrMetadataPayload::MasteringDisplay)
        }
        VideoHdrSideDataKind::ContentLightLevel => {
            parse_content_light_payload(data).map(VideoHdrMetadataPayload::ContentLightLevel)
        }
        VideoHdrSideDataKind::DynamicHdr10Plus
        | VideoHdrSideDataKind::DolbyVisionConfig
        | VideoHdrSideDataKind::IccProfile => None,
    }
}

fn parse_mastering_display_payload(data: &[u8]) -> Option<VideoMasteringDisplayMetadata> {
    let raw = read_unaligned_payload::<FfmpegMasteringDisplayMetadata>(data)?;
    let primaries = (raw.has_primaries != 0).then(|| VideoMasteringDisplayPrimaries {
        red: chromaticity_from_ffmpeg(raw.display_primaries[0]),
        green: chromaticity_from_ffmpeg(raw.display_primaries[1]),
        blue: chromaticity_from_ffmpeg(raw.display_primaries[2]),
        white_point: chromaticity_from_ffmpeg(raw.white_point),
    });
    let luminance = (raw.has_luminance != 0).then(|| VideoMasteringDisplayLuminance {
        min: rational_from_ffmpeg(raw.min_luminance),
        max: rational_from_ffmpeg(raw.max_luminance),
    });
    Some(VideoMasteringDisplayMetadata { primaries, luminance })
}

fn parse_content_light_payload(data: &[u8]) -> Option<VideoContentLightMetadata> {
    let raw = read_unaligned_payload::<FfmpegContentLightMetadata>(data)?;
    Some(VideoContentLightMetadata {
        max_content_light_level: raw.max_cll,
        max_frame_average_light_level: raw.max_fall,
    })
}

fn read_unaligned_payload<T: Copy>(data: &[u8]) -> Option<T> {
    if data.len() < std::mem::size_of::<T>() {
        return None;
    }
    Some(unsafe { std::ptr::read_unaligned(data.as_ptr().cast::<T>()) })
}

fn chromaticity_from_ffmpeg(raw: [FfmpegRational; 2]) -> VideoHdrChromaticity {
    VideoHdrChromaticity {
        x: rational_from_ffmpeg(raw[0]),
        y: rational_from_ffmpeg(raw[1]),
    }
}

fn rational_from_ffmpeg(raw: FfmpegRational) -> VideoHdrRational {
    VideoHdrRational::new(raw.num, raw.den)
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct FfmpegRational {
    num: c_int,
    den: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct FfmpegMasteringDisplayMetadata {
    display_primaries: [[FfmpegRational; 2]; 3],
    white_point: [FfmpegRational; 2],
    min_luminance: FfmpegRational,
    max_luminance: FfmpegRational,
    has_primaries: c_int,
    has_luminance: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct FfmpegContentLightMetadata {
    max_cll: u32,
    max_fall: u32,
}

fn capture_color_metadata(
    primaries: ffmpeg::util::color::Primaries,
    transfer: ffmpeg::util::color::TransferCharacteristic,
    matrix: ffmpeg::util::color::Space,
) -> VideoColorMetadata {
    VideoColorMetadata {
        primaries: primaries_tag(primaries),
        transfer: transfer_tag(transfer),
        matrix: matrix_tag(matrix),
    }
}

fn primaries_tag(value: ffmpeg::util::color::Primaries) -> VideoColorTag {
    let raw: ffmpeg::ffi::AVColorPrimaries = value.into();
    VideoColorTag {
        code: raw as i32,
        name: value.name().map(str::to_owned),
        specified: value != ffmpeg::util::color::Primaries::Unspecified,
    }
}

fn transfer_tag(value: ffmpeg::util::color::TransferCharacteristic) -> VideoColorTag {
    let raw: ffmpeg::ffi::AVColorTransferCharacteristic = value.into();
    VideoColorTag {
        code: raw as i32,
        name: value.name().map(str::to_owned),
        specified: value != ffmpeg::util::color::TransferCharacteristic::Unspecified,
    }
}

fn matrix_tag(value: ffmpeg::util::color::Space) -> VideoColorTag {
    let raw: ffmpeg::ffi::AVColorSpace = value.into();
    VideoColorTag {
        code: raw as i32,
        name: value.name().map(str::to_owned),
        specified: value != ffmpeg::util::color::Space::Unspecified,
    }
}

fn map_rational(value: ffmpeg::Rational) -> (Rational, bool) {
    let num = value.numerator();
    let den = value.denominator();
    if num <= 0 || den <= 0 {
        (Rational::new(0, 1), false)
    } else {
        (
            canonicalize_frame_rate(Rational::new(num as i64, den as i64)),
            true,
        )
    }
}

fn map_frame_rate_evidence(
    average: ffmpeg::Rational,
    codec: Option<ffmpeg::Rational>,
) -> (Rational, bool) {
    let mapped = map_rational(average);
    if mapped.1 {
        // Keep the actual container average, including VFR. A codec cadence is
        // only additional header evidence when the container provides no rate;
        // neither the timestamp time base nor a filename supplies a frame rate.
        mapped
    } else {
        codec.map(map_rational).unwrap_or(mapped)
    }
}

fn raw_dv_frame_rate(
    path: &Path,
    container: &str,
    parameters: &ffmpeg::codec::Parameters,
) -> Option<ffmpeg::Rational> {
    if container != "dv" || parameters.id() != ffmpeg::codec::Id::DVVIDEO {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0_u8; ffmpeg::ffi::DV_PROFILE_BYTES as usize];
    file.read_exact(&mut header).ok()?;
    // SAFETY: FFmpeg accepts this bounded DV_PROFILE_BYTES header and returns
    // null or a static profile. The codec parameters remain live for this read.
    let profile = unsafe {
        ffmpeg::ffi::av_dv_frame_profile(std::ptr::null(), header.as_ptr(), header.len() as u32)
            .as_ref()?
    };
    let raw = unsafe { &*parameters.as_ptr() };
    if profile.width != raw.width
        || profile.height != raw.height
        || profile.pix_fmt as i32 != raw.format
        || profile.frame_size <= 0
        || file.metadata().ok()?.len() < profile.frame_size as u64
        || profile.time_base.num <= 0
        || profile.time_base.den <= 0
    {
        return None;
    }
    // Raw DV's demuxer average may invert the later timestamp time base (for
    // example 1/60000), not the picture cadence. The validated DIF header's
    // profile owns cadence; stream PTS/time base remain untouched.
    Some(ffmpeg::Rational(
        profile.time_base.den,
        profile.time_base.num,
    ))
}

/// The decoder exports linear samples but omits OpenEXR chromaticities from
/// its CICP stream tags. Read the RGB file header once at probe time.
fn openexr_color_from_header(
    path: &Path,
    width: u32,
    height: u32,
) -> Option<DetectedColorInterpretation> {
    const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
    let file = std::fs::File::open(path).ok()?;
    let metadata =
        exr::prelude::MetaData::read_from_unbuffered(file.take(MAX_METADATA_BYTES), true)
            .map_err(|error| {
                tracing::debug!(?path, %error, "OpenEXR color header unavailable");
            })
            .ok()?;
    let [header] = metadata.headers.as_slice() else {
        return None;
    };
    if header.deep
        || header.layer_size.width() != width as usize
        || header.layer_size.height() != height as usize
    {
        return None;
    }
    let value = header.shared_attributes.chromaticities.map(|xy| {
        mondrian_core::RgbChromaticities::from_xy([
            [xy.red.x(), xy.red.y()],
            [xy.green.x(), xy.green.y()],
            [xy.blue.x(), xy.blue.y()],
            [xy.white.x(), xy.white.y()],
        ])
    });
    let candidate_color_space = value.map_or(Some(ColorSpace::LinearRec709), |xy| {
        xy.scene_linear_color_space()
    });
    let (source, confidence) = if candidate_color_space.is_some() {
        (
            VideoColorSpaceSource::Metadata,
            VideoColorInterpretationConfidence::High,
        )
    } else {
        (
            VideoColorSpaceSource::UnsupportedMetadata,
            VideoColorInterpretationConfidence::None,
        )
    };
    Some(DetectedColorInterpretation {
        candidate_color_space,
        confidence,
        source,
        method: VideoColorDetectionMethod::OpenExrHeader,
        evidence: vec![VideoColorInterpretationEvidence::OpenExrChromaticities { value }],
        warnings: Vec::new(),
        user_overridable: true,
    })
}

fn codec_defined_range(codec: ffmpeg::codec::Id, pixel: PixelFormat) -> Option<DecodedVideoRange> {
    // H.263 (01/2005) section 4.1 defines the BT.601 sample convention:
    // luma black/white 16/235, chroma extrema 16/240. This fixed convention
    // applies to admitted 8-bit H.263 pictures, not every untagged YUV codec.
    // Sorenson/Intel variants, unknown formats and other codecs stay unresolved.
    (matches!(codec, ffmpeg::codec::Id::H263 | ffmpeg::codec::Id::H263P)
        && pixel == PixelFormat::Yuv420p)
        .then_some(DecodedVideoRange::Limited)
}

#[allow(clippy::too_many_arguments)]
fn probe_range_convention(
    path: &Path,
    stream_index: usize,
    params: &ffmpeg::codec::Parameters,
    pixel: PixelFormat,
    range: DecodedVideoRange,
    metadata: &VideoColorMetadata,
    hdr: &[VideoHdrMetadataSummary],
) -> Option<VideoSamplingConvention> {
    use ffmpeg::codec::Id;
    // A VC-3 rule is evaluated from each decoded picture's CLV-derived matrix,
    // never from one first-packet range applied to the whole stream.
    if params.id() == Id::DNXHD {
        return Some(VideoSamplingConvention::DnxColorVolume);
    }
    if params.id() == Id::DVVIDEO {
        // The public FFmpeg DIF-profile parser supplies physical SD sampling
        // evidence for raw DV and DV wrapped in arbitrary admitted containers.
        let mut input = ffmpeg::format::input(path).ok()?;
        for (stream, packet) in input.packets().take(64) {
            if stream.index() != stream_index {
                continue;
            }
            let bytes = packet.data()?;
            if bytes.len() < ffmpeg::ffi::DV_PROFILE_BYTES as usize {
                return None;
            }
            let profile = unsafe {
                ffmpeg::ffi::av_dv_frame_profile(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len().try_into().ok()?,
                )
                .as_ref()?
            };
            let raw = unsafe { &*params.as_ptr() };
            return (profile.width == 720
                && matches!(profile.height, 480 | 576)
                && profile.width == raw.width
                && profile.height == raw.height
                && profile.pix_fmt as i32 == raw.format
                && profile.frame_size > 0
                && bytes.len() >= profile.frame_size as usize
                && pixel.bit_depth() == 8
                && !pixel.is_rgb())
            .then_some(VideoSamplingConvention::SdDv);
        }
        return None;
    }
    // This small, explicit SDR compatibility default does not alter raw range
    // facts or colorimetry. In particular, it cannot conceal PQ/HLG/HDR data,
    // unknown physical sampling, RGB, or high-bit-depth acquisition formats.
    (range == DecodedVideoRange::Unknown
        && pixel.bit_depth() == 8
        && !pixel.is_rgb()
        && matches!(
            params.id(),
            Id::MPEG4 | Id::MSMPEG4V1 | Id::MSMPEG4V2 | Id::MSMPEG4V3 | Id::FLV1 | Id::THEORA
        )
        && !matches!(metadata.transfer.code, 16 | 18)
        && hdr.iter().all(|entry| entry.kind == VideoHdrSideDataKind::IccProfile))
    .then_some(VideoSamplingConvention::LegacyVideoLevels)
}

fn duration_from_stream_ticks(ticks: i64, time_base: ffmpeg::Rational) -> Option<Duration> {
    let numerator = time_base.numerator();
    let denominator = time_base.denominator();
    if ticks <= 0 || numerator <= 0 || denominator <= 0 {
        return None;
    }
    let nanos = (ticks as u128)
        .checked_mul(numerator as u128)?
        .checked_mul(1_000_000_000)?
        .checked_div(denominator as u128)?;
    Some(Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64))
}

/// Selected-stream timing only: a container's longest stream cannot bound a
/// different picture stream. Native ticks remain authoritative when available.
fn video_stream_duration(
    ticks: i64,
    time_base: ffmpeg::Rational,
    start: i64,
    container: &str,
    tag: Option<&str>,
) -> (Option<Duration>, Option<mondrian_core::TimelineTime>) {
    let duration = duration_from_stream_ticks(ticks, time_base);
    let exact = exact_duration_from_stream_ticks(ticks, time_base);
    if duration.is_some()
        || !matches!(ticks, 0 | ffmpeg::ffi::AV_NOPTS_VALUE)
        || start != 0
        || !container.split(',').any(|name| matches!(name, "matroska" | "webm"))
    {
        return (duration, exact);
    }
    // FFmpeg writes per-track DURATION tags even when its demuxer leaves
    // AVStream.duration unknown. With a nonzero origin the tag can be an end
    // timestamp rather than a span; do not guess or subtract an assumed origin.
    // https://ffmpeg.org/doxygen/8.0/matroskaenc_8c_source.html
    // A tag supplies a declared span, not evidence of a native tick clock.
    (tag.and_then(parse_matroska_duration), None)
}

fn parse_matroska_duration(value: &str) -> Option<Duration> {
    // i64 seconds need at most 16 hour digits plus :MM:SS and nine decimals.
    // Bound work before trimming/scanning untrusted metadata.
    if value.len() > 32 {
        return None;
    }
    let mut parts = value.trim().split(':');
    let hours = parts.next()?;
    let minutes = parts.next()?;
    let seconds = parts.next()?;
    if parts.next().is_some() || minutes.len() != 2 {
        return None;
    }
    let unsigned = |value: &str| {
        (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| value.parse::<u64>().ok())
            .flatten()
    };
    let (seconds, fraction) =
        seconds.split_once('.').map_or((seconds, None), |(s, f)| (s, Some(f)));
    if seconds.len() != 2 {
        return None;
    }
    let hours = unsigned(hours)?;
    let minutes = unsigned(minutes)?;
    let seconds = unsigned(seconds)?;
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let total = hours.checked_mul(3600)?.checked_add(minutes * 60)?.checked_add(seconds)?;
    let (fraction, scale) = match fraction {
        Some(value) if !value.is_empty() && value.len() <= 9 => (
            u32::try_from(unsigned(value)?).ok()?,
            10_u32.pow(value.len() as u32),
        ),
        Some(_) => return None,
        None => (0, 1),
    };
    let duration = Duration::new(total, fraction.checked_mul(1_000_000_000 / scale)?);
    if duration.is_zero() {
        return None;
    }
    i64::try_from(total).ok()?;
    Some(duration)
}

fn exact_duration_from_stream_ticks(
    ticks: i64,
    time_base: ffmpeg::Rational,
) -> Option<mondrian_core::TimelineTime> {
    let numerator = i64::from(time_base.numerator());
    let denominator = i64::from(time_base.denominator());
    if ticks <= 0 || numerator <= 0 || denominator <= 0 {
        return None;
    }
    mondrian_core::TimelineTime::new(ticks, denominator)
        .ok()?
        .checked_scale(mondrian_core::TimeScale::new(numerator, 1).ok()?)
        .ok()
}

fn canonicalize_frame_rate(frame_rate: Rational) -> Rational {
    const TOLERANCE_PPM: i128 = 100;
    const NOMINAL_RATES: [Rational; 12] = [
        Rational::FPS_10,
        Rational::FPS_12,
        Rational::FPS_125,
        Rational::FPS_15,
        Rational::FPS_23976,
        Rational::FPS_24,
        Rational::FPS_25,
        Rational::FPS_2997,
        Rational::FPS_30,
        Rational::FPS_50,
        Rational::FPS_5994,
        Rational::FPS_60,
    ];

    NOMINAL_RATES
        .into_iter()
        .find(|nominal| {
            let cross_error = ((frame_rate.num as i128) * (nominal.den as i128)
                - (nominal.num as i128) * (frame_rate.den as i128))
                .abs();
            let nominal_cross = (nominal.num as i128).abs() * (frame_rate.den as i128).abs();
            cross_error.saturating_mul(1_000_000) <= nominal_cross.saturating_mul(TOLERANCE_PPM)
        })
        .unwrap_or(frame_rate)
}

fn map_pixel_format(pixel: ffmpeg::util::format::pixel::Pixel) -> Option<PixelFormat> {
    use ffmpeg::util::format::pixel::Pixel;

    match pixel {
        Pixel::YUV420P | Pixel::YUVJ420P => Some(PixelFormat::Yuv420p),
        Pixel::YUV411P => Some(PixelFormat::Yuv411p),
        Pixel::YUV422P | Pixel::YUVJ422P => Some(PixelFormat::Yuv422p),
        Pixel::YUV444P | Pixel::YUVJ444P => Some(PixelFormat::Yuv444p),
        Pixel::YUV420P10LE => Some(PixelFormat::Yuv420p10le),
        Pixel::YUV422P10LE => Some(PixelFormat::Yuv422p10le),
        Pixel::YUV444P10LE => Some(PixelFormat::Yuv444p10le),
        Pixel::YUV420P12LE => Some(PixelFormat::Yuv420p12le),
        Pixel::YUV422P12LE => Some(PixelFormat::Yuv422p12le),
        Pixel::YUV444P12LE => Some(PixelFormat::Yuv444p12le),
        Pixel::YUVA444P12LE => Some(PixelFormat::Yuva444p12le),
        Pixel::YUV420P16LE => Some(PixelFormat::Yuv420p16le),
        Pixel::YUV422P16LE => Some(PixelFormat::Yuv422p16le),
        Pixel::YUV444P16LE => Some(PixelFormat::Yuv444p16le),
        Pixel::GBRP10LE => Some(PixelFormat::Gbrp10le),
        Pixel::GBRP12LE => Some(PixelFormat::Gbrp12le),
        Pixel::GBRP16LE => Some(PixelFormat::Gbrp16le),
        Pixel::GBRAP10LE => Some(PixelFormat::Gbrap10le),
        Pixel::GBRAP12LE => Some(PixelFormat::Gbrap12le),
        Pixel::GBRAP16LE => Some(PixelFormat::Gbrap16le),
        #[cfg(mondrian_ffmpeg_8_0)]
        Pixel::GBRPF16LE => Some(PixelFormat::Gbrpf16le),
        #[cfg(mondrian_ffmpeg_8_0)]
        Pixel::GBRPF16BE => Some(PixelFormat::Gbrpf16be),
        #[cfg(mondrian_ffmpeg_8_0)]
        Pixel::GBRAPF16LE => Some(PixelFormat::Gbrapf16le),
        #[cfg(mondrian_ffmpeg_8_0)]
        Pixel::GBRAPF16BE => Some(PixelFormat::Gbrapf16be),
        Pixel::GBRPF32LE => Some(PixelFormat::Gbrpf32le),
        Pixel::GBRPF32BE => Some(PixelFormat::Gbrpf32be),
        Pixel::GBRAPF32LE => Some(PixelFormat::Gbrapf32le),
        Pixel::GBRAPF32BE => Some(PixelFormat::Gbrapf32be),
        Pixel::RGB24 => Some(PixelFormat::Rgb24),
        Pixel::BGR24 => Some(PixelFormat::Bgr24),
        Pixel::RGBA => Some(PixelFormat::Rgba),
        Pixel::BGRA => Some(PixelFormat::Bgra),
        Pixel::ARGB => Some(PixelFormat::Argb),
        Pixel::ABGR => Some(PixelFormat::Abgr),
        Pixel::RGBA64LE => Some(PixelFormat::Rgba64le),
        Pixel::NV12 => Some(PixelFormat::Nv12),
        Pixel::P010LE => Some(PixelFormat::P010),
        Pixel::P012LE => Some(PixelFormat::P012),
        Pixel::P016LE => Some(PixelFormat::P016),
        Pixel::BAYER_RGGB8 => Some(PixelFormat::BayerRggb8),
        Pixel::BAYER_BGGR8 => Some(PixelFormat::BayerBggr8),
        Pixel::BAYER_GBRG8 => Some(PixelFormat::BayerGbrg8),
        Pixel::BAYER_GRBG8 => Some(PixelFormat::BayerGrbg8),
        Pixel::BAYER_RGGB16LE => Some(PixelFormat::BayerRggb16le),
        Pixel::BAYER_BGGR16LE => Some(PixelFormat::BayerBggr16le),
        Pixel::BAYER_GBRG16LE => Some(PixelFormat::BayerGbrg16le),
        Pixel::BAYER_GRBG16LE => Some(PixelFormat::BayerGrbg16le),
        _ => None,
    }
}

fn camera_raw_pixel_format(raw: &mondrian_core::CameraRawMetadata) -> PixelFormat {
    use mondrian_core::CameraRawCfaPattern;
    match (raw.cfa_pattern, raw.bit_depth <= 8) {
        (CameraRawCfaPattern::Rggb, true) => PixelFormat::BayerRggb8,
        (CameraRawCfaPattern::Bggr, true) => PixelFormat::BayerBggr8,
        (CameraRawCfaPattern::Gbrg, true) => PixelFormat::BayerGbrg8,
        (CameraRawCfaPattern::Grbg, true) => PixelFormat::BayerGrbg8,
        (CameraRawCfaPattern::Rggb, false) => PixelFormat::BayerRggb16le,
        (CameraRawCfaPattern::Bggr, false) => PixelFormat::BayerBggr16le,
        (CameraRawCfaPattern::Gbrg, false) => PixelFormat::BayerGbrg16le,
        (CameraRawCfaPattern::Grbg, false) => PixelFormat::BayerGrbg16le,
    }
}

fn map_video_codec_profile(profile: ffmpeg::codec::Profile) -> VideoCodecProfile {
    use ffmpeg::codec::profile::{H264, HEVC};
    use ffmpeg::codec::Profile;

    match profile {
        Profile::Unknown | Profile::Reserved => VideoCodecProfile::Unknown,
        Profile::H264(H264::Constrained) => VideoCodecProfile::H264Constrained,
        Profile::H264(H264::Intra) => VideoCodecProfile::H264Intra,
        Profile::H264(H264::Baseline) => VideoCodecProfile::H264Baseline,
        Profile::H264(H264::ConstrainedBaseline) => VideoCodecProfile::H264ConstrainedBaseline,
        Profile::H264(H264::Main) => VideoCodecProfile::H264Main,
        Profile::H264(H264::Extended) => VideoCodecProfile::H264Extended,
        Profile::H264(H264::High) => VideoCodecProfile::H264High,
        Profile::H264(H264::High10) => VideoCodecProfile::H264High10,
        Profile::H264(H264::High10Intra) => VideoCodecProfile::H264High10Intra,
        Profile::H264(H264::High422) => VideoCodecProfile::H264High422,
        Profile::H264(H264::High422Intra) => VideoCodecProfile::H264High422Intra,
        Profile::H264(H264::High444) => VideoCodecProfile::H264High444,
        Profile::H264(H264::High444Predictive) => VideoCodecProfile::H264High444Predictive,
        Profile::H264(H264::High444Intra) => VideoCodecProfile::H264High444Intra,
        Profile::H264(H264::CAVLC444) => VideoCodecProfile::H264Cavlc444,
        Profile::HEVC(HEVC::Main) => VideoCodecProfile::HevcMain,
        Profile::HEVC(HEVC::Main10) => VideoCodecProfile::HevcMain10,
        Profile::HEVC(HEVC::MainStillPicture) => VideoCodecProfile::HevcMainStillPicture,
        Profile::HEVC(HEVC::Rext) => VideoCodecProfile::HevcRangeExtensions,
        _ => VideoCodecProfile::Other,
    }
}

fn map_channel_layout(layout: ffmpeg::ChannelLayout, reported_channels: u8) -> ChannelLayout {
    if layout.is_empty() {
        ChannelLayout::Unspecified(reported_channels)
    } else if !native_channel_order(&layout) {
        ChannelLayout::Unsupported(reported_channels)
    } else {
        exact_signal_layout_from_ffmpeg_mask(layout.bits(), reported_channels).map_or(
            ChannelLayout::Unsupported(reported_channels),
            ChannelLayout::Exact,
        )
    }
}

/// Whether the layout uses native channel-order semantics. ffmpeg-next
/// exposes the structured order only on the FFmpeg 7.0+ ABI; legacy bitmask
/// layouts are implicitly native order.
#[cfg(mondrian_ffmpeg_7_0)]
fn native_channel_order(layout: &ffmpeg::ChannelLayout) -> bool {
    layout.0.order == ffmpeg::ffi::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE
}

/// Legacy bitmask layouts carry no non-native order by construction.
#[cfg(not(mondrian_ffmpeg_7_0))]
fn native_channel_order(_layout: &ffmpeg::ChannelLayout) -> bool {
    true
}

fn normalized_stream_metadata(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn map_video_codec_with_profile(id: ffmpeg::codec::Id, profile: i32) -> VideoCodec {
    use ffmpeg::codec::Id;

    match id {
        Id::H264 => VideoCodec::H264,
        Id::HEVC => VideoCodec::H265,
        Id::AV1 => VideoCodec::Av1,
        Id::VP9 => VideoCodec::Vp9,
        Id::EXR => VideoCodec::OpenExr,
        Id::PRORES => VideoCodec::ProRes(match profile {
            ffmpeg::ffi::AV_PROFILE_PRORES_PROXY => ProResVariant::Proxy,
            ffmpeg::ffi::AV_PROFILE_PRORES_LT => ProResVariant::Lt,
            ffmpeg::ffi::AV_PROFILE_PRORES_HQ => ProResVariant::Hq,
            ffmpeg::ffi::AV_PROFILE_PRORES_4444 => ProResVariant::R4444,
            ffmpeg::ffi::AV_PROFILE_PRORES_XQ => ProResVariant::R4444Xq,
            _ => ProResVariant::Standard,
        }),
        Id::DNXHD
            if matches!(
                profile,
                ffmpeg::ffi::AV_PROFILE_DNXHR_LB
                    | ffmpeg::ffi::AV_PROFILE_DNXHR_SQ
                    | ffmpeg::ffi::AV_PROFILE_DNXHR_HQ
                    | ffmpeg::ffi::AV_PROFILE_DNXHR_HQX
                    | ffmpeg::ffi::AV_PROFILE_DNXHR_444
            ) =>
        {
            VideoCodec::DnxHr
        }
        Id::DNXHD => VideoCodec::DnxHd,
        Id::CFHD => VideoCodec::Cineform,
        Id::RAWVIDEO | Id::V210 | Id::V210X | Id::R210 => VideoCodec::Raw,
        other => VideoCodec::Other(format!("{other:?}")),
    }
}

fn media_probe_slow_threshold_ms() -> u64 {
    static THRESHOLD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *THRESHOLD.get_or_init(|| {
        std::env::var("MONDRIAN_MEDIA_PROBE_SLOW_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value >= 10)
            .unwrap_or(120)
    })
}

fn map_audio_codec(id: ffmpeg::codec::Id) -> AudioCodec {
    use ffmpeg::codec::Id;

    match id {
        Id::AAC => AudioCodec::Aac,
        Id::MP3 => AudioCodec::Mp3,
        Id::FLAC => AudioCodec::Flac,
        Id::OPUS => AudioCodec::Opus,
        Id::VORBIS => AudioCodec::Vorbis,
        Id::PCM_S16LE => AudioCodec::Pcm { bit_depth: 16 },
        Id::PCM_S24LE => AudioCodec::Pcm { bit_depth: 24 },
        Id::PCM_S32LE => AudioCodec::Pcm { bit_depth: 32 },
        other => AudioCodec::Other(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg::util::color::{Primaries, Space, TransferCharacteristic};

    fn display_matrix_bytes(matrix: [i32; 9]) -> Vec<u8> {
        matrix.into_iter().flat_map(i32::to_ne_bytes).collect()
    }

    #[test]
    fn display_matrix_classification_preserves_all_cardinal_orientations() {
        let fixed = 1 << 16;
        let unit = 1 << 30;
        for (matrix, expected) in [
            (
                [fixed, 0, 0, 0, fixed, 0, 0, 0, unit],
                PictureOrientation::Identity,
            ),
            (
                [0, fixed, 0, -fixed, 0, 0, 0, 0, unit],
                PictureOrientation::RotateClockwise90,
            ),
            (
                [-fixed, 0, 0, 0, -fixed, 0, 0, 0, unit],
                PictureOrientation::Rotate180,
            ),
            (
                [0, -fixed, 0, fixed, 0, 0, 0, 0, unit],
                PictureOrientation::RotateClockwise270,
            ),
            (
                [-fixed, 0, 0, 0, fixed, 0, 0, 0, unit],
                PictureOrientation::MirrorHorizontal,
            ),
            (
                [fixed, 0, 0, 0, -fixed, 0, 0, 0, unit],
                PictureOrientation::MirrorVertical,
            ),
            (
                [0, fixed, 0, fixed, 0, 0, 0, 0, unit],
                PictureOrientation::Transpose,
            ),
            (
                [0, -fixed, 0, -fixed, 0, 0, 0, 0, unit],
                PictureOrientation::Transverse,
            ),
        ] {
            assert_eq!(
                picture_orientation_from_display_matrix(&display_matrix_bytes(matrix)),
                expected
            );
        }
    }

    #[test]
    fn arbitrary_or_truncated_display_matrix_fails_closed() {
        let diagonal = 46_341;
        assert_eq!(
            picture_orientation_from_display_matrix(&display_matrix_bytes([
                diagonal,
                diagonal,
                0,
                -diagonal,
                diagonal,
                0,
                0,
                0,
                1 << 30,
            ])),
            PictureOrientation::Unsupported
        );
        assert_eq!(
            picture_orientation_from_display_matrix(&[0; 8]),
            PictureOrientation::Unsupported
        );
    }

    #[test]
    fn ffmpeg_field_orders_preserve_coded_and_display_order() {
        use ffmpeg::ffi::AVFieldOrder::*;
        assert_eq!(picture_field_transport_order(AV_FIELD_UNKNOWN), None);
        assert_eq!(picture_field_transport_order(AV_FIELD_PROGRESSIVE), None);
        assert_eq!(
            picture_field_transport_order(AV_FIELD_TT),
            Some(PictureFieldTransportOrder::TopTop)
        );
        assert_eq!(
            picture_field_transport_order(AV_FIELD_TB),
            Some(PictureFieldTransportOrder::TopBottom)
        );
        assert_eq!(
            picture_field_transport_order(AV_FIELD_BB),
            Some(PictureFieldTransportOrder::BottomBottom)
        );
        assert_eq!(
            picture_field_transport_order(AV_FIELD_BT),
            Some(PictureFieldTransportOrder::BottomTop)
        );
        assert_eq!(
            PictureFieldTransportOrder::TopBottom.display_field_order(),
            FieldOrder::LowerFirst
        );
        assert_eq!(
            PictureFieldTransportOrder::BottomTop.display_field_order(),
            FieldOrder::UpperFirst
        );
    }

    fn cicp_metadata_from_interpretation(
        interpretation: &DetectedColorInterpretation,
    ) -> Option<VideoColorMetadata> {
        interpretation.evidence.iter().find_map(|evidence| match evidence {
            VideoColorInterpretationEvidence::ExactCicpTags {
                primaries, transfer, matrix, ..
            }
            | VideoColorInterpretationEvidence::PartialCicpTags {
                primaries,
                transfer,
                matrix,
                ..
            } => Some(VideoColorMetadata {
                primaries: primaries.clone(),
                transfer: transfer.clone(),
                matrix: matrix.clone(),
            }),
            _ => None,
        })
    }

    fn executable_for_yuv(interpretation: &DetectedColorInterpretation) -> Option<ColorSpace> {
        let metadata = cicp_metadata_from_interpretation(interpretation)?;
        interpretation.executable_color_space_from_probe(Some(yuv_sampling()), Some(&metadata), &[])
    }

    fn executable_for_rgb(interpretation: &DetectedColorInterpretation) -> Option<ColorSpace> {
        let metadata = cicp_metadata_from_interpretation(interpretation)?;
        interpretation.executable_color_space_from_probe(Some(rgb_sampling()), Some(&metadata), &[])
    }

    fn yuv_sampling() -> ProvenVideoSampling {
        ProvenVideoSampling {
            pixel_format: PixelFormat::Yuv420p,
            bit_depth: 8,
            has_alpha: false,
        }
    }

    fn rgb_sampling() -> ProvenVideoSampling {
        ProvenVideoSampling {
            pixel_format: PixelFormat::Rgb24,
            bit_depth: 8,
            has_alpha: false,
        }
    }

    #[test]
    fn picture_probe_proves_one_frame_when_png_metadata_omits_count() {
        const ONE_PIXEL_PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00,
            0x00, 0xB5, 0x1C, 0x0C, 0x02, 0x00, 0x00, 0x00, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78,
            0xDA, 0x63, 0x64, 0xF8, 0x0F, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xE3, 0x66,
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let root = tempfile::tempdir().expect("picture probe tempdir");
        let path = root.path().join("single.png");
        std::fs::write(&path, ONE_PIXEL_PNG).expect("write PNG fixture");

        let info = probe_media_info(&path).expect("probe PNG");

        assert_eq!(
            info.primary_video().and_then(|video| video.total_frames),
            Some(1)
        );
    }

    #[test]
    fn picture_probe_rejects_a_two_frame_gif() {
        const TWO_FRAME_GIF: &[u8] = &[
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00,
            0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x21, 0xF9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2C,
            0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00,
            0x21, 0xF9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x4C, 0x01, 0x00, 0x3B,
        ];
        let root = tempfile::tempdir().expect("picture probe tempdir");
        let path = root.path().join("animated.gif");
        std::fs::write(&path, TWO_FRAME_GIF).expect("write GIF fixture");

        let exactly_one = probe_exactly_one_video_frame(&path, 0).expect("probe GIF frames");

        assert!(!exactly_one);
    }

    #[test]
    fn openexr_header_drives_verified_color_interpretation() {
        use exr::meta::attribute::Chromaticities;
        use exr::prelude::{
            Encoding, Image, Layer, LayerAttributes, SpecificChannels, Vec2, WritableImage,
        };

        let root = tempfile::tempdir().unwrap();
        let rec2020 = Chromaticities {
            red: Vec2(0.708, 0.292),
            green: Vec2(0.170, 0.797),
            blue: Vec2(0.131, 0.046),
            white: Vec2(0.3127, 0.3290),
        };
        let ap1 = Chromaticities {
            red: Vec2(0.713, 0.293),
            green: Vec2(0.165, 0.830),
            blue: Vec2(0.128, 0.044),
            white: Vec2(0.32168, 0.33767),
        };
        let foreign_white = Chromaticities { white: Vec2(0.3457, 0.3585), ..rec2020 };
        for (name, chromaticities, expected) in [
            ("rec2020", Some(rec2020), Some(ColorSpace::LinearRec2020)),
            ("acescg", Some(ap1), Some(ColorSpace::AcesCg)),
            ("default", None, Some(ColorSpace::LinearRec709)),
            ("custom", Some(foreign_white), None),
        ] {
            let path = root.path().join(format!("{name}.exr"));
            let mut image = Image::from_layer(Layer::new(
                (2, 1),
                LayerAttributes::default(),
                Encoding::SMALL_LOSSLESS,
                SpecificChannels::rgb(|_| (0.75_f32, -0.5_f32, 2.0_f32)),
            ));
            image.attributes.chromaticities = chromaticities;
            image.write().non_parallel().to_file(&path).unwrap();

            let probe = probe_media_info(&path).unwrap();
            let stream = probe.primary_video().unwrap();
            assert_eq!(stream.codec, VideoCodec::OpenExr);
            assert_eq!(
                stream.color_interpretation.method,
                VideoColorDetectionMethod::OpenExrHeader
            );
            assert_eq!(stream.executable_color_space(), expected, "{name}");
            let mut forged = stream.clone();
            forged.color_interpretation.evidence.clear();
            assert_eq!(forged.executable_color_space(), None);
        }
    }

    #[test]
    fn probe_maps_float_rgb_without_losing_precision_or_alpha() {
        use ffmpeg::util::format::pixel::Pixel;
        for (native, expected, alpha) in [
            (Pixel::GBRPF32LE, PixelFormat::Gbrpf32le, false),
            (Pixel::GBRPF32BE, PixelFormat::Gbrpf32be, false),
            (Pixel::GBRAPF32LE, PixelFormat::Gbrapf32le, true),
            (Pixel::GBRAPF32BE, PixelFormat::Gbrapf32be, true),
        ] {
            let format = map_pixel_format(native).expect("proven Float32 RGB format");
            assert_eq!(format, expected);
            assert_eq!(format.bit_depth(), 32);
            assert_eq!(format.has_alpha(), alpha);
            assert!(format.is_rgb());
        }
    }

    #[test]
    fn packed_rgb_probe_preserves_component_order_and_alpha() {
        use ffmpeg::util::format::pixel::Pixel;
        for (decoder, expected, alpha) in [
            (Pixel::RGB24, PixelFormat::Rgb24, false),
            (Pixel::BGR24, PixelFormat::Bgr24, false),
            (Pixel::RGBA, PixelFormat::Rgba, true),
            (Pixel::BGRA, PixelFormat::Bgra, true),
            (Pixel::ARGB, PixelFormat::Argb, true),
            (Pixel::ABGR, PixelFormat::Abgr, true),
        ] {
            let format = map_pixel_format(decoder).expect("proven packed RGB format");
            assert_eq!(format, expected);
            assert_eq!(format.bit_depth(), 8);
            assert_eq!(format.has_alpha(), alpha);
            assert!(format.is_rgb());
        }
    }

    #[test]
    fn attached_cover_art_does_not_become_a_timeline_picture_stream() {
        let root = tempfile::tempdir().expect("cover art fixture directory");
        let cover = root.path().join("cover.png");
        let path = root.path().join("misleading-video.mp4");
        // A complete one-pixel PNG, copied as attachment without a video encode.
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00,
            0x00, 0xb5, 0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78,
            0xda, 0x63, 0x64, 0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66,
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&cover, png).expect("cover PNG");
        let output = crate::ffmpeg_command()
            .expect("admit cover art fixture command")
            .args([
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=0.1",
            ])
            .arg("-i")
            .arg(&cover)
            .args([
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:a",
                "flac",
                "-c:v",
                "copy",
                "-disposition:v",
                "attached_pic",
                "-f",
                "flac",
            ])
            .arg(&path)
            .output()
            .expect("create audio with cover art");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let info = probe_media_info(&path).expect("probe actual audio container");
        assert!(info.has_audio);
        assert!(!info.has_video);
        assert!(info.video_streams.is_empty());
    }

    #[test]
    fn metadata_bytes_are_validated_before_color_and_label_interpretation() {
        let mut raw = std::ptr::null_mut();
        for (key, value) in [
            (c"handler_name", &b"Module de gestion vid\xe9o\0"[..]),
            (c"title", &b"invalid\xfftitle\0"[..]),
            (c"language", &b"eng\0"[..]),
            (c"com.sony.colorProfile", &b"S-Log3 S-Gamut3.Cine\0"[..]),
        ] {
            // SAFETY: these byte strings are NUL terminated; av_dict_set copies
            // both fields. The allocation is transferred to Dictionary below.
            assert_eq!(
                unsafe {
                    ffmpeg::ffi::av_dict_set(&mut raw, key.as_ptr(), value.as_ptr().cast(), 0)
                },
                0
            );
        }
        // SAFETY: raw is the uniquely owned dictionary created above.
        let metadata = unsafe { ffmpeg::Dictionary::own(raw) };
        assert_eq!(metadata_value(&metadata, "LANGUAGE"), Some("eng"));
        assert_eq!(metadata_value(&metadata, "title"), None);
        let hints = collect_color_metadata_hints(VideoColorMetadataHintScope::Stream, &metadata);
        assert_eq!(hints.len(), 1);
        assert_eq!(
            hints[0].detected_color_space,
            ColorSpace::SonySLog3SGamut3Cine
        );
        assert!(matches!(
            hints[0].authority,
            VideoColorMetadataHintAuthority::SourceDeclaration(_)
        ));
    }

    #[test]
    fn full_range_planar_layouts_preserve_sampling_without_changing_range() {
        use ffmpeg::util::format::pixel::Pixel;
        for (decoder, canonical) in [
            (Pixel::YUVJ420P, PixelFormat::Yuv420p),
            (Pixel::YUVJ422P, PixelFormat::Yuv422p),
            (Pixel::YUVJ444P, PixelFormat::Yuv444p),
        ] {
            assert_eq!(map_pixel_format(decoder), Some(canonical));
            assert_eq!(canonical.bit_depth(), 8);
            assert!(!canonical.has_alpha());
        }
        assert_eq!(
            decoded_video_range_from_ffmpeg(ffmpeg::util::color::Range::JPEG),
            DecodedVideoRange::Full
        );
    }

    #[test]
    fn raw_dv_cadence_comes_from_dif_header_instead_of_timestamp_tick_rate() {
        let root = tempfile::tempdir().expect("raw DV fixtures");
        for (size, rate, pixel, expected) in [
            ("720x576", "25", "yuv420p", Rational::FPS_25),
            ("720x480", "30000/1001", "yuv411p", Rational::FPS_2997),
        ] {
            let path = root.path().join(format!("{size}-misleading-name.bin"));
            let output = crate::ffmpeg_command()
                .expect("admit DV fixture command")
                .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
                .arg(format!("color=size={size}:rate={rate}"))
                .args([
                    "-frames:v",
                    "2",
                    "-threads",
                    "1",
                    "-c:v",
                    "dvvideo",
                    "-pix_fmt",
                    pixel,
                    "-f",
                    "dv",
                ])
                .arg(&path)
                .output()
                .expect("encode raw DV fixture");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let info = probe_media_info(&path).expect("probe raw DV by content");
            let video = info.primary_video().expect("DV picture stream");
            assert!(video.frame_rate_proven);
            assert_eq!(video.frame_rate, expected);
            assert!(video.proven_sampling().is_some());
            assert!(
                video.color_interpretation.evidence.iter().any(|entry| matches!(
                    entry,
                    VideoColorInterpretationEvidence::SamplingConvention {
                        convention: VideoSamplingConvention::SdDv,
                        ..
                    }
                ))
            );
            assert_eq!(
                crate::DecodedVideoRangeContract::from_video_stream(
                    mondrian_core::timeline_data::MediaRangeInterpretation::Auto,
                    video,
                )
                .baseline(),
                DecodedVideoRange::Limited
            );
            let contract = crate::PreviewSourceColorContract::new(
                ColorSpace::Rec709,
                crate::DecodedVideoRangeContract::OverrideFull,
            )
            .with_yuv_matrix_fallback(crate::DecodedVideoMatrix::Bt709)
            .with_video_stream_sampling(video);
            let expected_matrix = if video.height == 576 {
                crate::DecodedVideoMatrix::Bt470Bg
            } else {
                crate::DecodedVideoMatrix::Smpte170M
            };
            assert_eq!(
                contract.resolve_yuv_matrix(crate::DecodedVideoMatrix::Unknown),
                expected_matrix
            );
            assert_eq!(
                contract.range,
                crate::DecodedVideoRangeContract::OverrideFull,
                "sampling coefficients are independent of the authored range"
            );
            assert_eq!(
                contract.resolve_yuv_matrix(crate::DecodedVideoMatrix::Bt2020NonConstant),
                crate::DecodedVideoMatrix::Bt2020NonConstant,
                "explicit picture metadata remains authoritative"
            );
        }
    }

    #[test]
    fn fixed_codec_range_requires_its_exact_sampling_contract() {
        use ffmpeg::codec::Id;
        assert_eq!(
            codec_defined_range(Id::H263, PixelFormat::Yuv420p),
            Some(DecodedVideoRange::Limited)
        );
        assert_eq!(
            codec_defined_range(Id::H263P, PixelFormat::Yuv420p),
            Some(DecodedVideoRange::Limited)
        );
        for codec in [
            Id::H264,
            Id::MPEG4,
            Id::FLV1,
            Id::H263I,
            Id::THEORA,
            Id::DNXHD,
        ] {
            assert_eq!(codec_defined_range(codec, PixelFormat::Yuv420p), None);
        }
        assert_eq!(
            codec_defined_range(Id::H263, PixelFormat::Yuv420p10le),
            None
        );
        assert_eq!(codec_defined_range(Id::H263, PixelFormat::Rgba), None);
    }

    #[test]
    fn legacy_range_is_an_assumption_and_does_not_override_hdr_or_tags() {
        let mut params = ffmpeg::codec::Parameters::new();
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        for id in [
            ffmpeg::codec::Id::MPEG4,
            ffmpeg::codec::Id::MSMPEG4V3,
            ffmpeg::codec::Id::FLV1,
            ffmpeg::codec::Id::THEORA,
        ] {
            unsafe {
                (*params.as_mut_ptr()).codec_id = id.into();
            }
            assert_eq!(
                probe_range_convention(
                    Path::new("not-a-color-hint.mov"),
                    0,
                    &params,
                    PixelFormat::Yuv420p,
                    DecodedVideoRange::Unknown,
                    &metadata,
                    &[]
                ),
                Some(VideoSamplingConvention::LegacyVideoLevels)
            );
            assert_eq!(
                probe_range_convention(
                    Path::new("unused"),
                    0,
                    &params,
                    PixelFormat::Yuv420p,
                    DecodedVideoRange::Full,
                    &metadata,
                    &[]
                ),
                None
            );
            assert_eq!(
                probe_range_convention(
                    Path::new("unused"),
                    0,
                    &params,
                    PixelFormat::Yuv420p10le,
                    DecodedVideoRange::Unknown,
                    &metadata,
                    &[]
                ),
                None
            );
            let mut hdr = metadata.clone();
            hdr.transfer.code = 16;
            hdr.transfer.specified = true;
            assert_eq!(
                probe_range_convention(
                    Path::new("unused"),
                    0,
                    &params,
                    PixelFormat::Yuv420p,
                    DecodedVideoRange::Unknown,
                    &hdr,
                    &[]
                ),
                None
            );
        }
    }

    #[test]
    fn codec_cadence_fills_missing_average_without_retiming_vfr() {
        assert_eq!(
            map_frame_rate_evidence(ffmpeg::Rational(0, 0), Some(ffmpeg::Rational(2997, 100))),
            (Rational::new(30000, 1001), true)
        );
        assert_eq!(
            map_frame_rate_evidence(ffmpeg::Rational(13700, 563), Some(ffmpeg::Rational(120, 1))),
            (Rational::new(13700, 563), true)
        );
        assert_eq!(
            map_frame_rate_evidence(ffmpeg::Rational(0, 0), None),
            (Rational::new(0, 1), false)
        );
    }

    #[test]
    fn probe_mapping_keeps_unknown_frame_rate_and_pixel_format_unproven() {
        assert_eq!(
            map_rational(ffmpeg::Rational(0, 0)),
            (Rational::new(0, 1), false)
        );
        assert_eq!(
            map_pixel_format(ffmpeg::util::format::pixel::Pixel::None),
            None
        );
    }

    #[test]
    fn exact_stream_duration_preserves_native_clock_without_quantization() {
        use mondrian_core::TimelineTime;
        for (ticks, numerator, denominator) in [(1, 1, 3), (1001, 1, 30_000), (1, 1001, 30_000)] {
            assert_eq!(
                exact_duration_from_stream_ticks(ticks, ffmpeg::Rational(numerator, denominator)),
                Some(
                    TimelineTime::new(ticks * i64::from(numerator), i64::from(denominator))
                        .unwrap()
                )
            );
        }
        assert_eq!(
            exact_duration_from_stream_ticks(i64::MAX, ffmpeg::Rational(2, 2)),
            Some(TimelineTime::new(i64::MAX, 1).unwrap()),
            "reduce widened products before deciding representability"
        );
        assert_eq!(
            exact_duration_from_stream_ticks(i64::MAX, ffmpeg::Rational(2, 1)),
            None
        );
        for (ticks, numerator, denominator) in [
            (0, 1, 3),
            (-1, 1, 3),
            (i64::MIN, 1, 3),
            (1, 0, 1),
            (1, 1, 0),
            (1, -1, 3),
        ] {
            assert_eq!(
                exact_duration_from_stream_ticks(ticks, ffmpeg::Rational(numerator, denominator)),
                None
            );
        }
    }

    #[test]
    fn stream_duration_uses_stream_time_base_and_fails_closed() {
        assert_eq!(
            duration_from_stream_ticks(86_400_000, ffmpeg::Rational(1, 48_000)),
            Some(Duration::from_secs(30 * 60))
        );
        assert_eq!(
            duration_from_stream_ticks(0, ffmpeg::Rational(1, 48_000)),
            None
        );
        assert_eq!(duration_from_stream_ticks(1, ffmpeg::Rational(0, 1)), None);
    }

    #[test]
    fn matroska_track_duration_preserves_native_evidence_and_rejects_ambiguous_metadata() {
        for (tag, expected) in [
            ("00:00:02.000000000", Duration::from_secs(2)),
            ("01:02:03.125", Duration::new(3723, 125_000_000)),
            ("00:00:00.000000001", Duration::from_nanos(1)),
        ] {
            assert_eq!(parse_matroska_duration(tag), Some(expected));
        }
        for tag in [
            "",
            "0",
            "00:00:00",
            "-01:00:01",
            "+1:00:01",
            "00:60:00",
            "00:00:60",
            "00:00:01.",
            "00:00:01.0000000001",
            "00:00:01.1.1",
            "00:00:NaN",
            "99999999999999999999:00:00",
            "00:00:01:02",
        ] {
            assert!(parse_matroska_duration(tag).is_none(), "{tag}");
        }
        let unknown = ffmpeg::ffi::AV_NOPTS_VALUE;
        let base = ffmpeg::Rational(1, 1000);
        let valid = Some("00:00:02.000000000");
        assert_eq!(
            video_stream_duration(unknown, base, 0, "matroska,webm", valid),
            (Some(Duration::from_secs(2)), None),
            "declared tag duration is not native tick evidence"
        );
        for (ticks, start, container, tag) in [
            (unknown, 2_000, "matroska,webm", valid),
            (unknown, unknown, "matroska,webm", valid),
            (unknown, 0, "mov,mp4,m4a", valid),
            (unknown, 0, "matroska,webm", None),
            (-7, 0, "matroska,webm", valid),
        ] {
            assert_eq!(
                video_stream_duration(ticks, base, start, container, tag),
                (None, None)
            );
        }
        assert_eq!(
            video_stream_duration(1, ffmpeg::Rational(1, 3), 2_000, "matroska,webm", valid),
            (
                Some(Duration::from_nanos(333_333_333)),
                Some(mondrian_core::TimelineTime::new(1, 3).unwrap())
            ),
            "native stream clock wins, including nonzero-origin streams"
        );
    }

    #[test]
    fn probe_matroska_video_duration_uses_its_track_instead_of_longer_audio() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("different-track-durations.mkv");
        let output = crate::ffmpeg_command()
            .unwrap()
            .args([
                "-nostdin",
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=16x16:rate=2:duration=1",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-t",
                "3",
                "-map",
                "0:v:0",
                "-map",
                "1:a:0",
                "-c:v",
                "ffv1",
                "-threads",
                "1",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let info = probe_media_info(&path).unwrap();
        let video = info.primary_video().unwrap();
        assert_eq!(video.duration, Some(Duration::from_secs(1)));
        if let Some(exact) = video.exact_duration {
            assert_eq!(exact, mondrian_core::TimelineTime::ONE);
        }
        assert!(
            info.duration > video.duration.unwrap(),
            "another stream extends the container"
        );
    }

    #[test]
    fn h264_probe_uses_codec_range_across_containers_without_filename_color_inference() {
        let root =
            std::env::temp_dir().join(format!("mondrian-range-probe-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("range fixture directory");
        for extension in ["mp4", "mkv", "h264"] {
            let path = root.join(format!("HDR_P3PQ_SLog3-SGamut3-Cine.{extension}"));
            let output = crate::ffmpeg_command()
                .expect("admit range fixture command")
                .args([
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=64x32:r=24:d=0.25",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "2",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&path)
                .output()
                .expect("create H.264 fixture");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let probe = probe_media_info(&path).expect("probe H.264 fixture");
            let video = probe.primary_video().expect("primary stream");
            assert_eq!(video.color_range, DecodedVideoRange::Limited, "{extension}");
            assert!(video.proven_sampling().is_some());
            assert_eq!(
                video.executable_color_space(),
                None,
                "range is not a color-space declaration"
            );
            assert!(video
                .color_metadata_hints
                .iter()
                .all(|hint| hint.scope != VideoColorMetadataHintScope::FileName));
            assert!(
                video.color_interpretation.evidence.iter().any(|evidence| matches!(
                    evidence,
                    VideoColorInterpretationEvidence::H264SequenceRange {
                        range: DecodedVideoRange::Limited,
                        defaulted: true
                    }
                ))
            );
        }
        std::fs::remove_dir_all(root).expect("remove closed range fixtures");
    }

    #[test]
    fn production_labels_reject_ambiguity_and_non_displayable_input() {
        let keys = &["scene", "scene_number"];
        assert!(
            production_label([("scene", "B"), ("SCENE_NUMBER", "C")].into_iter(), keys).is_err()
        );
        let label = production_label(
            [("SCENE", "  十二  "), ("scene_number", "十二")].into_iter(),
            keys,
        )
        .unwrap()
        .unwrap();
        assert_eq!(label.as_str(), "十二");
        for invalid in ["", "   ", "two\nlines", &"x".repeat(1025)] {
            assert!(production_label([("scene", invalid)].into_iter(), keys).is_err());
            assert!(
                serde_json::from_value::<mondrian_core::ProductionLabel>(serde_json::json!(
                    invalid
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn production_labels_belong_to_the_selected_picture_stream() {
        let root = tempfile::tempdir().unwrap();
        for dual in [false, true] {
            let path = root.path().join(format!("labels-{dual}.mkv"));
            let mut command = crate::ffmpeg_command().unwrap();
            command.args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=64x64:r=25",
                "-map",
                "0:v",
            ]);
            if dual {
                command.args(["-map", "0:v", "-metadata:s:v:1", "scene=12B"]);
            }
            let output = command
                .args([
                    "-t",
                    "0.2",
                    "-c:v",
                    "mpeg4",
                    "-metadata",
                    "scene=container",
                    "-metadata",
                    "reel_name=R7",
                    "-metadata:s:v:0",
                    "scene=12A",
                    "-metadata:s:v:0",
                    "take=03",
                    "-metadata:s:v:0",
                    "keywords=夜景",
                ])
                .arg(path.as_os_str())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let probe = probe_media_info(&path).unwrap();
            assert_eq!(probe.video_streams.len(), if dual { 2 } else { 1 });
            let first = &probe.video_streams[0].production;
            assert_eq!(first.scene.as_ref().unwrap().as_str(), "12A");
            assert_eq!(first.take.as_ref().unwrap().as_str(), "03");
            assert_eq!(first.keywords.as_ref().unwrap().as_str(), "夜景");
            assert_eq!(
                first.reel.as_ref().map(|s| s.as_str()),
                (!dual).then_some("R7")
            );
            if dual {
                let second = &probe.video_streams[1].production;
                assert_eq!(second.scene.as_ref().unwrap().as_str(), "12B");
                assert_eq!(second.take, None);
                assert_eq!(second.reel, None);
            }
        }
    }

    #[test]
    fn probe_preserves_independent_source_timecodes_on_video_streams() {
        let root = tempfile::tempdir().expect("timecode fixture directory");
        let path = root.path().join("independent.mov");
        let output = crate::ffmpeg_command()
            .expect("admit timecode fixture command")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x64:r=25",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=64x64:r=24",
                "-map",
                "0:v",
                "-map",
                "1:v",
                "-t",
                "0.2",
                "-c:v",
                "mpeg4",
                "-metadata:s:v:0",
                "timecode=02:11:22:23",
                "-metadata:s:v:1",
                "timecode=03:22:11:12",
            ])
            .arg(&path)
            .output()
            .expect("create two-stream MOV");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let probe = probe_media_info(&path).expect("probe MOV");
        assert_eq!(probe.video_streams.len(), 2);
        for (index, rate, label) in [
            (0, Rational::FPS_25, "02:11:22:23"),
            (1, Rational::FPS_24, "03:22:11:12"),
        ] {
            let video = &probe.video_streams[index];
            assert_eq!(video.index, index as u32);
            assert_eq!(video.source_timecode, parse_source_timecode(rate, label));
            let origin = video.source_timecode.expect("stream-owned timecode");
            assert_eq!(origin.timecode_at_media_frame(0).unwrap().label(), label);
        }
    }

    #[test]
    fn source_timecode_rejects_invalid_or_unmatched_drop_frame_labels() {
        let parsed = parse_source_timecode(Rational::FPS_2997, "01:00:59;29").unwrap();
        assert_eq!(
            parsed.timecode_at_media_frame(1).unwrap().label(),
            "01:01:00;02"
        );
        assert_eq!(
            parse_source_timecode(Rational::FPS_2997, "01:01:00;00"),
            None
        );
        assert_eq!(parse_source_timecode(Rational::FPS_25, "01:00:00;00"), None);
        assert_eq!(parse_source_timecode(Rational::FPS_25, "01:00:00:25"), None);
    }

    #[test]
    fn probe_preserves_primary_video_stream_duration() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/small/h264-bframes.mp4");
        let info = probe_media_info(&path).expect("probe checked-in video fixture");
        let duration = info
            .primary_video()
            .and_then(|video| video.duration)
            .expect("fixture video stream duration");

        assert_eq!(duration, Duration::from_millis(1_200));
    }

    #[test]
    fn probe_mapping_canonicalizes_container_quantization_near_nominal_rate() {
        assert_eq!(
            map_rational(ffmpeg::Rational(19_200_000, 800_791)),
            (Rational::FPS_23976, true)
        );
        assert_eq!(
            map_rational(ffmpeg::Rational(24_01, 100)),
            (Rational::new(24_01, 100), true),
            "a rate outside the quantization tolerance must remain exact"
        );
    }

    #[test]
    fn probe_mapping_preserves_exact_h264_high_and_hevc_main10_profiles() {
        assert_eq!(
            map_video_codec_profile(ffmpeg::codec::Profile::H264(
                ffmpeg::codec::profile::H264::High
            )),
            VideoCodecProfile::H264High
        );
        assert_eq!(
            map_video_codec_profile(ffmpeg::codec::Profile::HEVC(
                ffmpeg::codec::profile::HEVC::Main10
            )),
            VideoCodecProfile::HevcMain10
        );
        assert_eq!(
            map_video_codec_profile(ffmpeg::codec::Profile::Unknown),
            VideoCodecProfile::Unknown
        );
    }

    #[test]
    fn probe_mapping_preserves_all_professional_codec_profiles() {
        use ffmpeg::codec::Id;
        use ffmpeg::ffi;

        // AV_PROFILE_* is available from the minimum supported FFmpeg 6.1;
        // the deprecated FF_PROFILE_* aliases are absent in newer headers.
        for (profile, expected) in [
            (ffi::AV_PROFILE_PRORES_PROXY, ProResVariant::Proxy),
            (ffi::AV_PROFILE_PRORES_LT, ProResVariant::Lt),
            (ffi::AV_PROFILE_PRORES_STANDARD, ProResVariant::Standard),
            (ffi::AV_PROFILE_PRORES_HQ, ProResVariant::Hq),
            (ffi::AV_PROFILE_PRORES_4444, ProResVariant::R4444),
            (ffi::AV_PROFILE_PRORES_XQ, ProResVariant::R4444Xq),
        ] {
            assert_eq!(
                map_video_codec_with_profile(Id::PRORES, profile),
                VideoCodec::ProRes(expected)
            );
        }
        for profile in [
            ffi::AV_PROFILE_DNXHR_LB,
            ffi::AV_PROFILE_DNXHR_SQ,
            ffi::AV_PROFILE_DNXHR_HQ,
            ffi::AV_PROFILE_DNXHR_HQX,
            ffi::AV_PROFILE_DNXHR_444,
        ] {
            assert_eq!(
                map_video_codec_with_profile(Id::DNXHD, profile),
                VideoCodec::DnxHr
            );
        }
        assert_eq!(
            map_video_codec_with_profile(Id::DNXHD, 0),
            VideoCodec::DnxHd
        );
        assert_eq!(
            map_video_codec_with_profile(Id::DNXHD, -99),
            VideoCodec::DnxHd
        );
    }

    #[test]
    fn probe_mapping_distinguishes_dnxhr_and_uncompressed_essence() {
        assert_eq!(
            map_video_codec_with_profile(
                ffmpeg::codec::Id::DNXHD,
                ffmpeg::ffi::AV_PROFILE_DNXHR_HQX,
            ),
            VideoCodec::DnxHr
        );
        assert_eq!(
            map_video_codec_with_profile(ffmpeg::codec::Id::DNXHD, 0),
            VideoCodec::DnxHd
        );
        assert_eq!(
            map_video_codec_with_profile(ffmpeg::codec::Id::V210, 0),
            VideoCodec::Raw
        );
        assert_eq!(
            map_video_codec_with_profile(ffmpeg::codec::Id::R210, 0),
            VideoCodec::Raw
        );
    }

    #[test]
    fn detect_color_space_marks_hdr_transfer_metadata() {
        let pq = detect_color_space(
            Primaries::BT2020,
            TransferCharacteristic::SMPTE2084,
            Space::BT2020NCL,
        );
        assert_eq!(pq.candidate_color_space, Some(ColorSpace::Rec2100Pq));
        assert_eq!(executable_for_yuv(&pq), Some(ColorSpace::Rec2100Pq));
        assert_eq!(pq.confidence, VideoColorInterpretationConfidence::High);
        assert_eq!(pq.source, VideoColorSpaceSource::Metadata);
        assert_eq!(pq.method, VideoColorDetectionMethod::CicpTags);
        assert!(matches!(
            pq.evidence.first(),
            Some(VideoColorInterpretationEvidence::ExactCicpTags {
                detected_color_space: ColorSpace::Rec2100Pq,
                ..
            })
        ));

        let hlg = detect_color_space(
            Primaries::BT2020,
            TransferCharacteristic::ARIB_STD_B67,
            Space::BT2020NCL,
        );
        assert_eq!(hlg.candidate_color_space, Some(ColorSpace::Rec2100Hlg));
        assert_eq!(executable_for_yuv(&hlg), Some(ColorSpace::Rec2100Hlg));
        assert_eq!(hlg.confidence, VideoColorInterpretationConfidence::High);
        assert_eq!(hlg.source, VideoColorSpaceSource::Metadata);
        assert_eq!(hlg.method, VideoColorDetectionMethod::CicpTags);
    }

    #[test]
    fn unsupported_cicp_combination_remains_unknown_with_raw_evidence() {
        let metadata = capture_color_metadata(
            Primaries::SMPTE432,
            TransferCharacteristic::SMPTE2084,
            Space::RGB,
        );
        let detection =
            detect_color_space_from_metadata(&metadata, &[], None, Some(rgb_sampling()));

        assert_eq!(detection.candidate_color_space, None);
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::None
        );
        assert_eq!(detection.source, VideoColorSpaceSource::UnsupportedMetadata);
        assert_eq!(
            detection.method,
            VideoColorDetectionMethod::UnsupportedCicpTags
        );
        assert!(matches!(
            detection.evidence.first(),
            Some(VideoColorInterpretationEvidence::UnsupportedCicpTags {
                primaries,
                transfer,
                matrix,
            }) if primaries.name.as_deref() == Some("smpte432")
                && transfer.name.as_deref() == Some("smpte2084")
                && matrix.name.as_deref().is_some_and(|name| name == "gbr" || name == "rgb")
        ));
        assert!(detection
            .warnings
            .contains(&VideoColorInterpretationWarning::UnsupportedCicpTags));
        assert!(!detection.warnings.iter().any(|warning| matches!(
            warning,
            VideoColorInterpretationWarning::PartialCicpTags { .. }
        )));

        let diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Full,
            sampling: None,
            interpretation: detection,
            metadata: Some(metadata),
            metadata_hints: Vec::new(),
            hdr_metadata: Vec::new(),
        };
        let summary = diagnostic.issue_summary();
        assert_eq!(summary.missing_cicp_tags, 0);
        assert_eq!(summary.unsupported_cicp_tags, 1);

        let mut aggregate = VideoColorDiagnosticIssueAggregate::default();
        aggregate.observe(&diagnostic);
        assert_eq!(aggregate.method_missing_metadata, 0);
        assert_eq!(aggregate.method_unsupported_cicp_tags, 1);
        assert_eq!(aggregate.missing_cicp_tags, 0);
        assert_eq!(aggregate.unsupported_cicp_tags, 1);
    }

    #[test]
    fn declared_camera_metadata_preserves_unsupported_cicp_as_a_warning() {
        let metadata = capture_color_metadata(
            Primaries::SMPTE432,
            TransferCharacteristic::SMPTE2084,
            Space::RGB,
        );
        let hint = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "camera_profile",
            "ARRI LogC4 / AWG4",
        )
        .expect("declared camera profile");

        let detection = interpret_video_color_metadata(
            &metadata,
            Some(rgb_sampling()),
            std::slice::from_ref(&hint),
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::ArriLogC4WideGamut4)
        );
        assert_eq!(detection.source, VideoColorSpaceSource::Metadata);
        assert_eq!(detection.method, VideoColorDetectionMethod::MetadataHint);
        assert!(detection
            .warnings
            .contains(&VideoColorInterpretationWarning::UnsupportedCicpTags));
        assert!(detection.evidence.iter().any(|evidence| matches!(
            evidence,
            VideoColorInterpretationEvidence::UnsupportedCicpTags { .. }
        )));
    }

    #[test]
    fn detect_color_space_does_not_invent_srgb_from_rgb_sampling() {
        let detection = detect_color_space(
            Primaries::BT709,
            TransferCharacteristic::Unspecified,
            Space::RGB,
        );

        assert_eq!(detection.candidate_color_space, None);
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::None
        );
        assert_eq!(detection.source, VideoColorSpaceSource::UnsupportedMetadata);
        assert_eq!(
            detection.method,
            VideoColorDetectionMethod::UnsupportedCicpTags
        );
        assert!(detection
            .warnings
            .contains(&VideoColorInterpretationWarning::UnsupportedCicpTags));
    }

    #[test]
    fn detect_color_space_uses_rgb_sampling_without_losing_rec709_colorimetry() {
        let detection =
            detect_color_space(Primaries::BT709, TransferCharacteristic::BT709, Space::RGB);

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::Rec709));
        assert_eq!(detection.source, VideoColorSpaceSource::Metadata);
        assert_eq!(detection.method, VideoColorDetectionMethod::CicpTags);
        assert_eq!(
            executable_for_rgb(&detection),
            Some(ColorSpace::Rec709),
            "complete CICP plus proven RGB sampling is executable without a YCbCr matrix"
        );
    }

    #[test]
    fn detect_color_space_recognizes_exact_pal_and_ntsc_rec601_tags() {
        let pal = detect_color_space(
            Primaries::BT470BG,
            TransferCharacteristic::GAMMA28,
            Space::BT470BG,
        );
        assert_eq!(pal.candidate_color_space, Some(ColorSpace::Rec601Pal));
        assert_eq!(pal.confidence, VideoColorInterpretationConfidence::High);

        let ntsc = detect_color_space(
            Primaries::SMPTE170M,
            TransferCharacteristic::SMPTE170M,
            Space::SMPTE170M,
        );
        assert_eq!(ntsc.candidate_color_space, Some(ColorSpace::Rec601Ntsc));
        assert_eq!(ntsc.confidence, VideoColorInterpretationConfidence::High);
    }

    #[test]
    fn detect_color_space_uses_matrix_metadata_when_primaries_are_missing() {
        let detection = detect_color_space(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::BT709,
        );

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::Rec709));
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::Medium
        );
        assert_eq!(detection.source, VideoColorSpaceSource::Metadata);
        assert_eq!(detection.method, VideoColorDetectionMethod::CicpTags);
        assert!(matches!(
            detection.evidence.first(),
            Some(VideoColorInterpretationEvidence::PartialCicpTags {
                detected_color_space: ColorSpace::Rec709,
                ..
            })
        ));
        assert_eq!(executable_for_rgb(&detection), None);

        let mut unproven = detection.clone();
        unproven.evidence.clear();
        assert_eq!(
            executable_for_rgb(&unproven),
            None,
            "partial CICP remains non-executable regardless of confidence"
        );
        let mut contradictory = detection;
        contradictory.candidate_color_space = Some(ColorSpace::Rec2020);
        assert_eq!(executable_for_rgb(&contradictory), None);
    }

    #[test]
    fn complete_colorimetry_requires_explicit_supported_matrix_for_yuv() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::Unspecified,
        );
        let detection = detect_color_space_from_metadata(&metadata, &[], None, None);

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::Rec709));
        assert_eq!(detection.method, VideoColorDetectionMethod::CicpTags);
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(ProvenVideoSampling {
                    pixel_format: PixelFormat::Yuv420p,
                    bit_depth: 8,
                    has_alpha: false,
                }),
                Some(&metadata),
                &[],
            ),
            None
        );

        let rgb_sampling = ProvenVideoSampling {
            pixel_format: PixelFormat::Rgb24,
            bit_depth: 8,
            has_alpha: false,
        };
        let rgb = detect_color_space_from_metadata(&metadata, &[], None, Some(rgb_sampling));
        assert_eq!(
            rgb.executable_color_space_from_probe(Some(rgb_sampling), Some(&metadata), &[]),
            Some(ColorSpace::Rec709),
            "proven RGB sampling has no YCbCr matrix obligation"
        );
    }

    #[test]
    fn explicit_supported_yuv_matrix_is_independent_of_rgb_colorimetry() {
        let detection = detect_color_space(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT2020NCL,
        );

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::Rec709));
        assert_eq!(executable_for_yuv(&detection), Some(ColorSpace::Rec709));
    }

    #[test]
    fn detect_color_space_does_not_claim_missing_metadata_as_rec709() {
        let detection = detect_color_space(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );

        assert_eq!(detection.candidate_color_space, None);
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::None
        );
        assert_eq!(detection.source, VideoColorSpaceSource::MissingMetadata);
        assert_eq!(detection.method, VideoColorDetectionMethod::MissingMetadata);
        assert!(detection.warnings.contains(&VideoColorInterpretationWarning::MissingCicpTags));
    }

    #[test]
    fn detect_color_space_uses_icc_profile_when_cicp_is_missing() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let icc_profile = IccColorProfileHint {
            mapping: mondrian_core::icc::IccColorSpaceMapping::Mapped {
                color_space: ColorSpace::DisplayP3,
                method: mondrian_core::icc::IccColorSpaceMappingMethod::ProfileName,
            },
            profile_name: Some("Display P3".to_owned()),
        };

        let detection = detect_color_space_from_metadata(
            &metadata,
            &[],
            Some(&icc_profile),
            Some(rgb_sampling()),
        );

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::DisplayP3));
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::Medium
        );
        assert_eq!(detection.source, VideoColorSpaceSource::Metadata);
        assert_eq!(detection.method, VideoColorDetectionMethod::IccProfile);
        assert_eq!(
            detection
                .executable_color_space_from_probe(Some(rgb_sampling()), Some(&metadata), &[],),
            None,
            "a profile description is not verified chromaticity/TRC evidence"
        );
        assert!(
            detection.evidence.contains(&VideoColorInterpretationEvidence::IccProfile {
                mapped_color_space: Some(ColorSpace::DisplayP3),
                profile_name: Some("Display P3".to_owned()),
            })
        );
        assert!(detection.warnings.contains(&VideoColorInterpretationWarning::MissingCicpTags));
    }

    #[test]
    fn icc_profile_keeps_conflicting_descriptive_hint_as_ignored_evidence() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let hint = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::Container,
            key: "comment".to_string(),
            value: "converted from Apple Log".to_string(),
            detected_color_space: ColorSpace::AppleLogBt2020,
            authority: VideoColorMetadataHintAuthority::DiagnosticSuggestion,
        };
        let icc_profile = IccColorProfileHint {
            mapping: mondrian_core::icc::IccColorSpaceMapping::Mapped {
                color_space: ColorSpace::DisplayP3,
                method: mondrian_core::icc::IccColorSpaceMappingMethod::ProfileName,
            },
            profile_name: Some("Display P3".to_owned()),
        };

        let detection = detect_color_space_from_metadata(
            &metadata,
            std::slice::from_ref(&hint),
            Some(&icc_profile),
            Some(rgb_sampling()),
        );

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::DisplayP3));
        assert_eq!(detection.method, VideoColorDetectionMethod::IccProfile);
        assert!(detection.evidence.contains(&metadata_hint_evidence(&hint)));
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::LowerPriorityMetadataHints {
                selected_method: VideoColorDetectionMethod::IccProfile,
                selected_color_space: ColorSpace::DisplayP3,
                ignored: vec![hint],
            }
        ));
    }

    #[test]
    fn unmapped_icc_profile_never_becomes_implicit_rec709() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let icc_profile = IccColorProfileHint {
            mapping: mondrian_core::icc::IccColorSpaceMapping::Unmapped {
                profile_color_space: "RGB".to_owned(),
                reason: "generic RGB profile has no managed mapping".to_owned(),
            },
            profile_name: Some("Generic Monitor Profile".to_owned()),
        };

        let detection = detect_color_space_from_metadata(
            &metadata,
            &[],
            Some(&icc_profile),
            Some(rgb_sampling()),
        );

        assert_eq!(detection.candidate_color_space, None);
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::None
        );
        assert_eq!(detection.method, VideoColorDetectionMethod::MissingMetadata);
        assert!(
            detection.evidence.contains(&VideoColorInterpretationEvidence::IccProfile {
                mapped_color_space: None,
                profile_name: Some("Generic Monitor Profile".to_owned()),
            })
        );
        assert!(detection.warnings.iter().any(|warning| matches!(
            warning,
            VideoColorInterpretationWarning::IccProfileUnmapped { profile_name, reason }
                if profile_name.as_deref() == Some("Generic Monitor Profile")
                    && reason.contains("no managed mapping")
        )));

        let diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Unknown,
            sampling: None,
            interpretation: detection,
            metadata: Some(metadata),
            metadata_hints: Vec::new(),
            hdr_metadata: vec![VideoHdrMetadataSummary {
                kind: VideoHdrSideDataKind::IccProfile,
                payload_size: 128,
                payload: None,
            }],
        };
        let summary = diagnostic.issue_summary();
        assert_eq!(summary.icc_profile_unmapped, 1);
        assert!(summary.has_icc_profile);
        assert!(summary.has_user_visible_warnings);
    }

    #[test]
    fn unmapped_icc_does_not_hide_complete_low_confidence_metadata_hint() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let hint = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::FileName,
            key: "filename".to_owned(),
            value: "A001_Sony_S-Log3_S-Gamut3.Cine.mov".to_owned(),
            detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
            authority: VideoColorMetadataHintAuthority::DiagnosticSuggestion,
        };
        let icc_profile = IccColorProfileHint {
            mapping: mondrian_core::icc::IccColorSpaceMapping::Unmapped {
                profile_color_space: "RGB".to_owned(),
                reason: "unknown primaries".to_owned(),
            },
            profile_name: Some("Unknown RGB".to_owned()),
        };

        let detection = detect_color_space_from_metadata(
            &metadata,
            std::slice::from_ref(&hint),
            Some(&icc_profile),
            Some(rgb_sampling()),
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::Low
        );
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            None
        );
        assert!(detection.evidence.contains(&icc_profile_evidence(&icc_profile)));
        assert!(detection.warnings.iter().any(|warning| matches!(
            warning,
            VideoColorInterpretationWarning::IccProfileUnmapped { .. }
        )));
    }

    #[test]
    fn detect_color_space_reports_icc_cicp_mismatch_without_changing_cicp_decision() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let icc_profile = IccColorProfileHint {
            mapping: mondrian_core::icc::IccColorSpaceMapping::Mapped {
                color_space: ColorSpace::DisplayP3,
                method: mondrian_core::icc::IccColorSpaceMappingMethod::ProfileName,
            },
            profile_name: Some("Display P3".to_owned()),
        };

        let detection = detect_color_space_from_metadata(
            &metadata,
            &[],
            Some(&icc_profile),
            Some(yuv_sampling()),
        );

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::Rec709));
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::High
        );
        assert_eq!(detection.method, VideoColorDetectionMethod::CicpTags);
        assert!(
            detection.evidence.contains(&VideoColorInterpretationEvidence::IccProfile {
                mapped_color_space: Some(ColorSpace::DisplayP3),
                profile_name: Some("Display P3".to_owned()),
            })
        );
        assert!(
            detection.warnings.contains(&VideoColorInterpretationWarning::IccCicpMismatch {
                icc_color_space: ColorSpace::DisplayP3,
                cicp_color_space: ColorSpace::Rec709,
            })
        );
    }

    #[test]
    fn metadata_hint_identifies_camera_log_spaces() {
        let slog3 = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("slog3 metadata hint");
        assert_eq!(slog3.detected_color_space, ColorSpace::SonySLog3SGamut3Cine);
        assert!(slog3.is_executable_declaration());

        let apple_log = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Container,
            "com.apple.proapps.cameraLog",
            "Apple Log",
        )
        .expect("apple log metadata hint");
        assert_eq!(apple_log.detected_color_space, ColorSpace::AppleLogBt2020);
        assert!(apple_log.is_executable_declaration());

        let logc4 = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "camera_profile",
            "ARRI LogC4",
        )
        .expect("arri logc4 metadata hint");
        assert_eq!(logc4.detected_color_space, ColorSpace::ArriLogC4WideGamut4);
        assert_eq!(
            logc4.authority,
            VideoColorMetadataHintAuthority::DiagnosticSuggestion,
            "a generic dictionary key has no acquisition-source semantics"
        );
    }

    #[test]
    fn arbitrary_key_with_declaration_suffix_stays_diagnostic_only() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let hint = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "not_a_color_space",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("recognized value remains visible as a diagnostic candidate");

        assert_eq!(
            hint.authority,
            VideoColorMetadataHintAuthority::DiagnosticSuggestion
        );
        let mut detection = interpret_video_color_metadata(
            &metadata,
            Some(rgb_sampling()),
            std::slice::from_ref(&hint),
        );
        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            None
        );
        detection.confidence = VideoColorInterpretationConfidence::High;
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            None,
            "confidence cannot upgrade a free-form field into execution authority"
        );
    }

    #[test]
    fn namespaced_camera_profile_is_an_explicit_high_confidence_declaration() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let hint = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("complete Sony color profile declaration");

        let detection = interpret_video_color_metadata(
            &metadata,
            Some(yuv_sampling()),
            std::slice::from_ref(&hint),
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::High
        );
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(yuv_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            Some(ColorSpace::SonySLog3SGamut3Cine),
            "an exact namespaced declaration may override contradictory CICP color identity once the raw sampling and matrix are proven"
        );
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::MetadataHintOverridesCicpTags {
                selected: hint,
                cicp_color_space: ColorSpace::Rec709,
                cicp_metadata: metadata,
            }
        ));
    }

    #[test]
    fn metadata_hint_identifies_scene_linear_aces_and_slog2_sources() {
        for (key, value, expected) in [
            ("oiio:ColorSpace", "ACES2065-1", ColorSpace::Aces2065_1),
            ("ocio:ColorSpace", "ACEScg", ColorSpace::AcesCg),
            ("ocio:ColorSpace", "ACEScct", ColorSpace::AcesCct),
            (
                "ocio:ColorSpace",
                "Linear Rec.2020",
                ColorSpace::LinearRec2020,
            ),
            (
                "camera_profile",
                "Sony S-Log2 / S-Gamut",
                ColorSpace::SonySLog2SGamut,
            ),
        ] {
            let hint =
                parse_video_color_metadata_hint(VideoColorMetadataHintScope::Stream, key, value)
                    .unwrap_or_else(|| panic!("missing metadata hint for {key}={value}"));
            assert_eq!(hint.detected_color_space, expected);
        }
    }

    #[test]
    fn declared_metadata_parser_covers_every_supported_camera_log_gamut_pair() {
        let cases = [
            ("Apple Log", ColorSpace::AppleLogBt2020),
            ("Sony S-Log2 / S-Gamut", ColorSpace::SonySLog2SGamut),
            ("Sony S-Log3 / S-Gamut3", ColorSpace::SonySLog3SGamut3),
            (
                "Sony S-Log3 / S-Gamut3.Cine",
                ColorSpace::SonySLog3SGamut3Cine,
            ),
            ("ARRI LogC3 / AWG3", ColorSpace::ArriLogC3WideGamut3),
            ("ARRI LogC4 / AWG4", ColorSpace::ArriLogC4WideGamut4),
            (
                "Canon Log2 / Cinema Gamut D55",
                ColorSpace::CanonLog2CinemaGamutD55,
            ),
            (
                "Canon Log3 / Cinema Gamut D55",
                ColorSpace::CanonLog3CinemaGamutD55,
            ),
            ("Panasonic V-Log / V-Gamut", ColorSpace::PanasonicVLogVGamut),
            (
                "RED Log3G10 / REDWideGamutRGB",
                ColorSpace::RedLog3G10WideGamutRgb,
            ),
            (
                "Blackmagic Film / Wide Gamut Gen 5",
                ColorSpace::BlackmagicFilmWideGamutGen5,
            ),
            ("DJI D-Log / D-Gamut", ColorSpace::DjiDLogDGamut),
            (
                "DaVinci Intermediate / Wide Gamut",
                ColorSpace::DavinciIntermediateWideGamut,
            ),
        ];

        for (value, expected) in cases {
            let hint = parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Stream,
                "camera_profile",
                value,
            )
            .unwrap_or_else(|| panic!("supported metadata declaration was not parsed: {value}"));
            assert_eq!(hint.detected_color_space, expected, "value={value}");
        }
    }

    #[test]
    fn complete_filename_pair_is_only_a_low_confidence_fallback() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let hint = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::FileName,
            "filename",
            "A001_Sony_S-Log3_S-Gamut3.Cine.mov",
        )
        .expect("complete filename pair should be preserved as evidence");

        let detection = interpret_video_color_metadata(
            &metadata,
            Some(yuv_sampling()),
            std::slice::from_ref(&hint),
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::Low
        );
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            None
        );
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::DescriptiveMetadataHintInference { selected: hint }
        ));
    }

    #[test]
    fn metadata_hint_ignores_ambiguous_log_words() {
        assert_eq!(
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Container,
                "log",
                "enabled"
            ),
            None
        );
        assert_eq!(
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Stream,
                "camera_profile",
                "S-Log3",
            ),
            None
        );
        assert_eq!(
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::FileName,
                "filename",
                "clip-Sony-Slog3.mov",
            ),
            None
        );
        assert_eq!(
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::FileName,
                "filename",
                "clip-RED-Log3G10.mov",
            ),
            None
        );
    }

    #[test]
    fn exact_vendor_declaration_overrides_cicp_delivery_tags_for_camera_log() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let hint = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("Sony declaration");

        let detection = detect_color_space_from_metadata(
            &metadata,
            std::slice::from_ref(&hint),
            None,
            Some(yuv_sampling()),
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::High
        );
        assert_eq!(detection.source, VideoColorSpaceSource::Metadata);
        assert_eq!(detection.method, VideoColorDetectionMethod::MetadataHint);
        assert!(matches!(
            detection.evidence.first(),
            Some(VideoColorInterpretationEvidence::MetadataHint {
                detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
                ..
            })
        ));
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::MetadataHintOverridesCicpTags {
                selected: hint,
                cicp_color_space: ColorSpace::Rec709,
                cicp_metadata: metadata
            }
        ));
    }

    #[test]
    fn descriptive_metadata_text_cannot_override_exact_cicp_tags() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let hint = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::Container,
            key: "comment".to_string(),
            value: "graded from S-Log3 / S-Gamut3.Cine".to_string(),
            detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
            authority: VideoColorMetadataHintAuthority::DiagnosticSuggestion,
        };

        let detection = interpret_video_color_metadata(
            &metadata,
            Some(yuv_sampling()),
            std::slice::from_ref(&hint),
        );

        assert_eq!(detection.candidate_color_space, Some(ColorSpace::Rec709));
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::High
        );
        assert_eq!(detection.method, VideoColorDetectionMethod::CicpTags);
        assert!(detection.evidence.contains(&metadata_hint_evidence(&hint)));
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::LowerPriorityMetadataHints {
                selected_method: VideoColorDetectionMethod::CicpTags,
                selected_color_space: ColorSpace::Rec709,
                ignored: vec![hint.clone()],
            }
        ));
        let diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Unknown,
            sampling: None,
            interpretation: detection.clone(),
            metadata: Some(metadata),
            metadata_hints: vec![hint],
            hdr_metadata: Vec::new(),
        };
        let summary = diagnostic.issue_summary();
        assert_eq!(summary.lower_priority_metadata_hints, 1);
        assert_eq!(summary.ignored_lower_priority_metadata_hints, 1);
    }

    #[test]
    fn descriptive_metadata_text_is_a_diagnosed_low_confidence_fallback() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let hint = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::Container,
            key: "comment".to_string(),
            value: "source is S-Log3 / S-Gamut3.Cine".to_string(),
            detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
            authority: VideoColorMetadataHintAuthority::DiagnosticSuggestion,
        };

        let mut detection = interpret_video_color_metadata(
            &metadata,
            Some(rgb_sampling()),
            std::slice::from_ref(&hint),
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(
            detection.confidence,
            VideoColorInterpretationConfidence::Low
        );
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            None
        );
        detection.confidence = VideoColorInterpretationConfidence::High;
        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                std::slice::from_ref(&hint),
            ),
            None,
            "descriptive provenance must remain non-executable if confidence scoring changes"
        );
        assert_eq!(detection.method, VideoColorDetectionMethod::MetadataHint);
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::DescriptiveMetadataHintInference { selected: hint }
        ));
    }

    #[test]
    fn explicit_metadata_declaration_wins_independent_of_dictionary_order() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let descriptive = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::Stream,
            key: "comment".to_string(),
            value: "converted from S-Log3 / S-Gamut3.Cine".to_string(),
            detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
            authority: VideoColorMetadataHintAuthority::DiagnosticSuggestion,
        };
        let declared = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("Sony declaration");

        let forward = interpret_video_color_metadata(
            &metadata,
            Some(rgb_sampling()),
            &[descriptive.clone(), declared.clone()],
        );
        let reverse = interpret_video_color_metadata(
            &metadata,
            Some(rgb_sampling()),
            &[declared.clone(), descriptive.clone()],
        );

        assert_eq!(
            forward, reverse,
            "probe interpretation must not depend on metadata dictionary order"
        );
        assert_eq!(
            forward.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(forward.confidence, VideoColorInterpretationConfidence::High);
        assert_eq!(
            forward.executable_color_space_from_probe(
                Some(rgb_sampling()),
                Some(&metadata),
                &[descriptive.clone(), declared],
            ),
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert!(
            !forward.warnings.iter().any(|warning| matches!(
                warning,
                VideoColorInterpretationWarning::MultipleMetadataHints { .. }
            )),
            "a corroborating diagnostic comment is evidence, not an ambiguity"
        );
    }

    #[test]
    fn stream_declaration_has_stable_priority_over_container_declaration() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let container = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::Container,
            key: "camera_profile".to_string(),
            value: "Apple Log".to_string(),
            detected_color_space: ColorSpace::AppleLogBt2020,
            authority: VideoColorMetadataHintAuthority::SourceDeclaration(
                VideoColorMetadataDeclaration::SourceColorSpace,
            ),
        };
        let stream = VideoColorMetadataHint {
            scope: VideoColorMetadataHintScope::Stream,
            key: "camera_profile".to_string(),
            value: "ARRI LogC4".to_string(),
            detected_color_space: ColorSpace::ArriLogC4WideGamut4,
            authority: VideoColorMetadataHintAuthority::SourceDeclaration(
                VideoColorMetadataDeclaration::SourceColorSpace,
            ),
        };

        let detection = interpret_video_color_metadata(
            &metadata,
            Some(yuv_sampling()),
            &[container.clone(), stream.clone()],
        );

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::ArriLogC4WideGamut4)
        );
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::MultipleMetadataHints {
                selected: stream,
                ignored: vec![container],
            }
        ));
    }

    #[test]
    fn conflicting_stream_declarations_are_diagnostic_only_in_any_probe_order() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let sony = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("Sony declaration");
        let apple = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.apple.proapps.cameraLog",
            "Apple Log",
        )
        .expect("Apple declaration");

        let forward_hints = vec![sony.clone(), apple.clone()];
        let reverse_hints = vec![apple.clone(), sony.clone()];
        let forward =
            interpret_video_color_metadata(&metadata, Some(yuv_sampling()), &forward_hints);
        let reverse =
            interpret_video_color_metadata(&metadata, Some(yuv_sampling()), &reverse_hints);
        assert_eq!(
            forward.candidate_color_space, reverse.candidate_color_space,
            "even the diagnostic representative must not depend on dictionary order"
        );

        for (hints, detection) in [(forward_hints, forward), (reverse_hints, reverse)] {
            assert_eq!(
                detection.confidence,
                VideoColorInterpretationConfidence::Medium
            );
            assert_eq!(
                detection.executable_color_space_from_probe(
                    Some(yuv_sampling()),
                    Some(&metadata),
                    &hints,
                ),
                None,
                "probe dictionary order cannot select a pixel identity"
            );
            assert!(detection.evidence.contains(&metadata_hint_evidence(&sony)));
            assert!(detection.evidence.contains(&metadata_hint_evidence(&apple)));
            assert!(detection.warnings.iter().any(|warning| matches!(
                warning,
                VideoColorInterpretationWarning::MultipleMetadataHints { .. }
            )));
        }
    }

    #[test]
    fn agreeing_stream_declarations_merge_and_override_container_scope() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let sony = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("Sony declaration");
        let apple = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Container,
            "com.apple.proapps.cameraLog",
            "Apple Log",
        )
        .expect("Apple declaration");
        let hints = vec![apple, sony.clone(), sony];

        let detection = interpret_video_color_metadata(&metadata, Some(yuv_sampling()), &hints);

        assert_eq!(
            detection.executable_color_space_from_probe(
                Some(yuv_sampling()),
                Some(&metadata),
                &hints,
            ),
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
    }

    #[test]
    fn multiple_metadata_hints_keep_selected_and_ignored_evidence() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let hints = vec![
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Stream,
                "com.sony.colorProfile",
                "S-Log3 / S-Gamut3.Cine",
            )
            .expect("Sony declaration"),
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Container,
                "com.apple.proapps.cameraLog",
                "Apple Log",
            )
            .expect("Apple declaration"),
        ];

        let detection =
            detect_color_space_from_metadata(&metadata, &hints, None, Some(yuv_sampling()));

        assert_eq!(
            detection.candidate_color_space,
            Some(ColorSpace::SonySLog3SGamut3Cine)
        );
        assert_eq!(detection.evidence.len(), 2);
        assert!(detection.warnings.contains(
            &VideoColorInterpretationWarning::MultipleMetadataHints {
                selected: hints[0].clone(),
                ignored: vec![hints[1].clone()],
            }
        ));
    }

    #[test]
    fn video_color_diagnostic_summary_includes_warning_context() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let hint = parse_video_color_metadata_hint(
            VideoColorMetadataHintScope::Stream,
            "com.sony.colorProfile",
            "S-Log3 / S-Gamut3.Cine",
        )
        .expect("Sony declaration");
        let interpretation = detect_color_space_from_metadata(
            &metadata,
            std::slice::from_ref(&hint),
            None,
            Some(yuv_sampling()),
        );
        let diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Limited,
            sampling: Some(yuv_sampling()),
            interpretation,
            metadata: Some(metadata),
            metadata_hints: vec![hint],
            hdr_metadata: Vec::new(),
        };

        let summary = diagnostic.summary();

        assert!(summary.contains("hint_overrides_cicp"));
        assert!(summary.contains(
            "Stream:SourceDeclaration(SonyColorProfile):com.sony.colorProfile=S-Log3 / S-Gamut3.Cine->SonySLog3SGamut3Cine"
        ));
        assert!(summary.contains("cicp=Rec709"));
        assert!(summary.contains("primaries=bt709"));
    }

    #[test]
    fn video_color_diagnostic_issue_summary_counts_structured_warnings_and_hdr() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let hints = vec![
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Stream,
                "com.sony.colorProfile",
                "S-Log3 / S-Gamut3.Cine",
            )
            .expect("Sony declaration"),
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Container,
                "com.apple.proapps.cameraLog",
                "Apple Log",
            )
            .expect("Apple declaration"),
        ];
        let interpretation =
            detect_color_space_from_metadata(&metadata, &hints, None, Some(yuv_sampling()));
        let diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Limited,
            sampling: Some(yuv_sampling()),
            interpretation,
            metadata: Some(metadata),
            metadata_hints: hints,
            hdr_metadata: vec![
                VideoHdrMetadataSummary {
                    kind: VideoHdrSideDataKind::MasteringDisplayMetadata,
                    payload_size: 88,
                    payload: None,
                },
                VideoHdrMetadataSummary {
                    kind: VideoHdrSideDataKind::ContentLightLevel,
                    payload_size: 8,
                    payload: None,
                },
                VideoHdrMetadataSummary {
                    kind: VideoHdrSideDataKind::IccProfile,
                    payload_size: 128,
                    payload: None,
                },
            ],
        };

        assert_eq!(
            diagnostic.issue_summary(),
            VideoColorDiagnosticIssueSummary {
                executable_color_space: Some(ColorSpace::SonySLog3SGamut3Cine),
                confidence: VideoColorInterpretationConfidence::High,
                source: VideoColorSpaceSource::Metadata,
                method: VideoColorDetectionMethod::MetadataHint,
                has_raw_cicp_metadata: true,
                metadata_hint_count: 2,
                evidence_count: 2,
                warning_count: 2,
                multiple_metadata_hints: 1,
                ignored_metadata_hints: 1,
                metadata_hint_overrides_cicp_tags: 1,
                lower_priority_metadata_hints: 0,
                ignored_lower_priority_metadata_hints: 0,
                partial_cicp_tags: 0,
                missing_cicp_tags: 0,
                unsupported_cicp_tags: 0,
                decoder_unavailable: 0,
                hdr_side_data_count: 3,
                has_mastering_display_metadata: true,
                has_content_light_metadata: true,
                has_dynamic_hdr10_plus: false,
                has_dolby_vision_config: false,
                has_icc_profile: true,
                icc_cicp_mismatch: 0,
                icc_profile_unmapped: 0,
                has_user_visible_warnings: true,
            }
        );
    }

    #[test]
    fn video_color_diagnostic_issue_summary_reports_missing_and_decoder_unavailable() {
        let missing_interpretation = detect_color_space(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );
        let missing_diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Unknown,
            sampling: None,
            interpretation: missing_interpretation,
            metadata: None,
            metadata_hints: Vec::new(),
            hdr_metadata: Vec::new(),
        };
        let missing_summary = missing_diagnostic.issue_summary();

        assert_eq!(missing_summary.executable_color_space, None);
        assert_eq!(
            missing_summary.confidence,
            VideoColorInterpretationConfidence::None
        );
        assert!(!missing_summary.has_raw_cicp_metadata);
        assert_eq!(missing_summary.missing_cicp_tags, 1);
        assert_eq!(missing_summary.unsupported_cicp_tags, 0);
        assert_eq!(missing_summary.decoder_unavailable, 0);
        assert!(missing_summary.has_user_visible_warnings);

        let unavailable_interpretation = DetectedColorInterpretation::decoder_unavailable();
        let unavailable_diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Unknown,
            sampling: None,
            interpretation: unavailable_interpretation,
            metadata: None,
            metadata_hints: Vec::new(),
            hdr_metadata: Vec::new(),
        };
        let unavailable_summary = unavailable_diagnostic.issue_summary();

        assert_eq!(
            unavailable_summary.method,
            VideoColorDetectionMethod::DecoderUnavailable
        );
        assert_eq!(unavailable_summary.decoder_unavailable, 1);
        assert_eq!(unavailable_summary.missing_cicp_tags, 0);
        assert_eq!(unavailable_summary.unsupported_cicp_tags, 0);
        assert!(unavailable_summary.has_user_visible_warnings);
    }

    #[test]
    fn video_color_diagnostic_issue_aggregate_accumulates_machine_readable_totals() {
        let metadata = capture_color_metadata(
            Primaries::BT709,
            TransferCharacteristic::BT709,
            Space::BT709,
        );
        let hints = vec![
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Stream,
                "com.sony.colorProfile",
                "S-Log3 / S-Gamut3.Cine",
            )
            .expect("Sony declaration"),
            parse_video_color_metadata_hint(
                VideoColorMetadataHintScope::Container,
                "com.apple.proapps.cameraLog",
                "Apple Log",
            )
            .expect("Apple declaration"),
        ];
        let metadata_interpretation =
            detect_color_space_from_metadata(&metadata, &hints, None, Some(yuv_sampling()));
        let metadata_diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Limited,
            sampling: Some(yuv_sampling()),
            interpretation: metadata_interpretation,
            metadata: Some(metadata),
            metadata_hints: hints,
            hdr_metadata: vec![
                VideoHdrMetadataSummary {
                    kind: VideoHdrSideDataKind::MasteringDisplayMetadata,
                    payload_size: 88,
                    payload: None,
                },
                VideoHdrMetadataSummary {
                    kind: VideoHdrSideDataKind::ContentLightLevel,
                    payload_size: 8,
                    payload: None,
                },
            ],
        };
        let unavailable_interpretation = DetectedColorInterpretation::decoder_unavailable();
        let unavailable_diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Unknown,
            sampling: None,
            interpretation: unavailable_interpretation,
            metadata: None,
            metadata_hints: Vec::new(),
            hdr_metadata: vec![VideoHdrMetadataSummary {
                kind: VideoHdrSideDataKind::IccProfile,
                payload_size: 128,
                payload: None,
            }],
        };

        let aggregate = VideoColorDiagnosticIssueAggregate::from_diagnostics([
            &metadata_diagnostic,
            &unavailable_diagnostic,
        ]);

        assert_eq!(
            aggregate,
            VideoColorDiagnosticIssueAggregate {
                diagnostics: 2,
                diagnostics_with_executable_color_space: 1,
                diagnostics_with_warnings: 2,
                diagnostics_with_raw_cicp_metadata: 1,
                diagnostics_with_metadata_hints: 1,
                diagnostics_with_hdr_metadata: 2,
                method_metadata_hint: 1,
                method_icc_profile: 0,
                method_cicp_tags: 0,
                method_openexr_header: 0,
                method_missing_metadata: 0,
                method_unsupported_cicp_tags: 0,
                method_decoder_unavailable: 1,
                confidence_high: 1,
                confidence_medium: 0,
                confidence_low: 0,
                confidence_none: 1,
                metadata_hint_count: 2,
                evidence_count: 3,
                warning_count: 3,
                multiple_metadata_hints: 1,
                ignored_metadata_hints: 1,
                metadata_hint_overrides_cicp_tags: 1,
                lower_priority_metadata_hints: 0,
                ignored_lower_priority_metadata_hints: 0,
                partial_cicp_tags: 0,
                missing_cicp_tags: 0,
                unsupported_cicp_tags: 0,
                decoder_unavailable: 1,
                hdr_side_data_count: 3,
                diagnostics_with_mastering_display_metadata: 1,
                diagnostics_with_content_light_metadata: 1,
                diagnostics_with_dynamic_hdr10_plus: 0,
                diagnostics_with_dolby_vision_config: 0,
                diagnostics_with_icc_profile: 1,
                diagnostics_with_icc_cicp_mismatch: 0,
                diagnostics_with_icc_profile_unmapped: 0,
            }
        );
    }

    #[test]
    fn hdr_side_data_kind_mapping_identifies_static_and_dynamic_hdr_metadata() {
        use ffmpeg::codec::packet::side_data::Type;

        assert_eq!(
            map_hdr_side_data_kind(Type::MasteringDisplayMetadata),
            Some(VideoHdrSideDataKind::MasteringDisplayMetadata)
        );
        assert_eq!(
            map_hdr_side_data_kind(Type::ContentLightLevel),
            Some(VideoHdrSideDataKind::ContentLightLevel)
        );
        assert_eq!(
            map_hdr_side_data_kind(Type::DYNAMIC_HDR10_PLUS),
            Some(VideoHdrSideDataKind::DynamicHdr10Plus)
        );
        assert_eq!(map_hdr_side_data_kind(Type::Palette), None);
    }

    #[test]
    fn hdr_mastering_display_payload_parses_and_formats_x265_metadata() {
        use ffmpeg::codec::packet::side_data::Type;

        let raw = FfmpegMasteringDisplayMetadata {
            display_primaries: [
                [raw_q(34_000, 50_000), raw_q(16_000, 50_000)],
                [raw_q(13_250, 50_000), raw_q(34_500, 50_000)],
                [raw_q(7_500, 50_000), raw_q(3_000, 50_000)],
            ],
            white_point: [raw_q(15_635, 50_000), raw_q(16_450, 50_000)],
            min_luminance: raw_q(1, 10_000),
            max_luminance: raw_q(1000, 1),
            has_primaries: 1,
            has_luminance: 1,
        };

        let payload = parse_hdr_metadata_payload(Type::MasteringDisplayMetadata, bytes_of(&raw))
            .expect("valid mastering display payload");

        let VideoHdrMetadataPayload::MasteringDisplay(metadata) = payload else {
            panic!("expected mastering display payload");
        };
        assert_eq!(
            metadata.to_x265_master_display().as_deref(),
            Some("G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)")
        );
    }

    #[test]
    fn hdr_content_light_payload_parses_and_formats_x265_metadata() {
        use ffmpeg::codec::packet::side_data::Type;

        let raw = FfmpegContentLightMetadata { max_cll: 1000, max_fall: 400 };
        let payload = parse_hdr_metadata_payload(Type::ContentLightLevel, bytes_of(&raw))
            .expect("valid content light payload");

        let VideoHdrMetadataPayload::ContentLightLevel(metadata) = payload else {
            panic!("expected content light payload");
        };
        assert_eq!(metadata.to_x265_max_cll(), "1000,400");
    }

    #[test]
    fn undersized_hdr_payload_is_not_parsed() {
        use ffmpeg::codec::packet::side_data::Type;

        assert_eq!(
            parse_hdr_metadata_payload(Type::MasteringDisplayMetadata, &[0; 8]),
            None
        );
        assert_eq!(
            parse_hdr_metadata_payload(Type::ContentLightLevel, &[0; 4]),
            None
        );
    }

    #[test]
    fn hdr_payload_abi_mirrors_ffmpeg_side_data_layout() {
        assert_eq!(std::mem::size_of::<FfmpegRational>(), 8);
        assert_eq!(std::mem::align_of::<FfmpegRational>(), 4);
        assert_eq!(std::mem::size_of::<FfmpegMasteringDisplayMetadata>(), 88);
        assert_eq!(std::mem::align_of::<FfmpegMasteringDisplayMetadata>(), 4);
        assert_eq!(std::mem::size_of::<FfmpegContentLightMetadata>(), 8);
        assert_eq!(std::mem::align_of::<FfmpegContentLightMetadata>(), 4);
    }

    #[test]
    fn capture_color_metadata_preserves_raw_cicp_tags() {
        let metadata = capture_color_metadata(
            Primaries::BT2020,
            TransferCharacteristic::SMPTE2084,
            Space::BT2020NCL,
        );

        assert!(metadata.primaries.specified);
        assert!(metadata.transfer.specified);
        assert!(metadata.matrix.specified);
        assert_eq!(metadata.primaries.name.as_deref(), Some("bt2020"));
        assert_eq!(metadata.transfer.name.as_deref(), Some("smpte2084"));
        assert_eq!(metadata.matrix.name.as_deref(), Some("bt2020nc"));
    }

    #[test]
    fn capture_color_metadata_marks_unspecified_tags() {
        let metadata = capture_color_metadata(
            Primaries::Unspecified,
            TransferCharacteristic::Unspecified,
            Space::Unspecified,
        );

        assert!(!metadata.primaries.specified);
        assert!(!metadata.transfer.specified);
        assert!(!metadata.matrix.specified);
        assert_eq!(metadata.primaries.name, None);
        assert_eq!(metadata.transfer.name, None);
        assert_eq!(metadata.matrix.name, None);
    }

    #[test]
    fn video_color_diagnostic_summary_includes_source_detection_and_raw_tags() {
        let metadata = capture_color_metadata(
            Primaries::BT2020,
            TransferCharacteristic::SMPTE2084,
            Space::BT2020NCL,
        );
        let diagnostic = VideoColorDiagnostic {
            color_range: DecodedVideoRange::Limited,
            sampling: Some(yuv_sampling()),
            interpretation: detect_color_space_from_metadata(
                &metadata,
                &[],
                None,
                Some(yuv_sampling()),
            ),
            metadata: Some(metadata),
            metadata_hints: vec![VideoColorMetadataHint {
                scope: VideoColorMetadataHintScope::Stream,
                key: "camera_profile".to_string(),
                value: "S-Log3 / S-Gamut3.Cine".to_string(),
                detected_color_space: ColorSpace::SonySLog3SGamut3Cine,
                authority: VideoColorMetadataHintAuthority::SourceDeclaration(
                    VideoColorMetadataDeclaration::SourceColorSpace,
                ),
            }],
            hdr_metadata: vec![VideoHdrMetadataSummary {
                kind: VideoHdrSideDataKind::MasteringDisplayMetadata,
                payload_size: 88,
                payload: Some(VideoHdrMetadataPayload::MasteringDisplay(
                    VideoMasteringDisplayMetadata { primaries: None, luminance: None },
                )),
            }],
        };

        let summary = diagnostic.summary();

        assert!(summary.contains("source=Metadata"));
        assert!(summary.contains("method=CicpTags"));
        assert!(summary.contains("candidate=Rec2100Pq"));
        assert!(summary.contains("executable=Rec2100Pq"));
        assert!(summary.contains("range=Limited"));
        assert!(summary.contains("confidence=High"));
        assert!(summary.contains("overridable=true"));
        assert!(summary.contains("primaries=bt2020"));
        assert!(summary.contains("transfer=smpte2084"));
        assert!(summary.contains("matrix=bt2020nc"));
        assert!(summary.contains("camera_profile=S-Log3 / S-Gamut3.Cine"));
        assert!(summary.contains("MasteringDisplayMetadata(bytes=88,payload=master_display"));
    }
    #[test]
    fn media_probe_reads_static_hdr_metadata_from_first_decoded_frame() {
        let path = std::env::temp_dir().join(format!(
            "mondrian-media-frame-hdr-probe-{}.mp4",
            std::process::id()
        ));
        let output = crate::ffmpeg_command().expect("admit HDR probe fixture command")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=16x16:r=1:d=1",
                "-frames:v",
                "1",
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-color_range",
                "tv",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "smpte2084",
                "-colorspace",
                "bt2020nc",
                "-x265-params",
                "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400",
            ])
            .arg(&path)
            .output()
            .expect("launch ffmpeg HDR fixture");
        assert!(
            output.status.success(),
            "ffmpeg HDR fixture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let info = probe_media_info(&path).expect("probe encoded HDR fixture");
        let video = info.primary_video().expect("video stream");
        let mastering = video
            .hdr_metadata
            .iter()
            .find(|summary| summary.kind == VideoHdrSideDataKind::MasteringDisplayMetadata)
            .and_then(|summary| summary.payload.as_ref());
        let content_light = video
            .hdr_metadata
            .iter()
            .find(|summary| summary.kind == VideoHdrSideDataKind::ContentLightLevel)
            .and_then(|summary| summary.payload.as_ref());
        let _ = std::fs::remove_file(path);

        assert!(matches!(
            mastering,
            Some(VideoHdrMetadataPayload::MasteringDisplay(_))
        ));
        assert!(matches!(
            content_light,
            Some(VideoHdrMetadataPayload::ContentLightLevel(_))
        ));
    }

    #[test]
    fn frame_hdr_probe_consumes_one_input_for_interleaved_streams() {
        let directory = tempfile::tempdir().expect("HDR probe fixture directory");
        let path = directory.path().join("two-hdr-streams.mp4");
        let output = crate::ffmpeg_command().expect("admit HDR fixture command")
            .args([
                "-nostdin", "-hide_banner", "-loglevel", "error", "-n",
                "-filter_threads", "2",
                "-f", "lavfi", "-i", "color=red:s=16x16:r=2:d=1",
                "-f", "lavfi", "-i", "color=blue:s=16x16:r=2:d=1",
                "-map", "0:v", "-map", "1:v", "-c:v", "libx265",
                "-pix_fmt", "yuv420p10le", "-threads", "2",
                "-color_range", "tv", "-color_primaries", "bt2020",
                "-color_trc", "smpte2084", "-colorspace", "bt2020nc",
                "-x265-params:v:0",
                "pools=1:frame-threads=1:log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:max-cll=1000,400",
                "-x265-params:v:1",
                "pools=1:frame-threads=1:log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:max-cll=2000,600",
            ])
            .arg(&path).output().expect("encode interleaved HDR fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        crate::ffmpeg_runtime::ensure_ffmpeg_initialized(&path).expect("initialize FFmpeg");
        let mut input = ffmpeg::format::input(&path).expect("open original input");
        assert!(probe_first_frames_hdr_metadata(&mut input, &[]).is_empty());
        // The metadata supplement must consume the original input owner, not
        // reopen a pathname that may no longer identify the same object.
        #[cfg(unix)]
        std::fs::remove_file(&path).expect("unlink already-open fixture");
        let results = probe_first_frames_hdr_metadata(&mut input, &[u32::MAX, 0, 1]);
        assert_eq!(results.len(), 3);
        assert!(matches!(
            results[0].1,
            Err(FrameHdrProbeError::StreamUnavailable(u32::MAX))
        ));
        for (position, expected) in [(1, (1000, 400)), (2, (2000, 600))] {
            let (stream, metadata) = &results[position];
            assert_eq!(*stream, (position - 1) as u32);
            let metadata = metadata.as_ref().expect("first frame metadata");
            let content = metadata
                .iter()
                .find_map(|item| match &item.payload {
                    Some(VideoHdrMetadataPayload::ContentLightLevel(content)) => Some(content),
                    _ => None,
                })
                .expect("stream-specific content light metadata");
            assert_eq!(
                (
                    content.max_content_light_level,
                    content.max_frame_average_light_level
                ),
                expected
            );
        }
    }

    #[test]
    fn audio_layout_probe_preserves_standard_and_custom_speaker_semantics() {
        assert_eq!(
            map_channel_layout(ffmpeg::ChannelLayout::_5POINT1, 6),
            ChannelLayout::Exact(AudioChannelLayout::Surround51Side)
        );
        assert_eq!(
            map_channel_layout(ffmpeg::ChannelLayout::_5POINT1_BACK, 6),
            ChannelLayout::Exact(AudioChannelLayout::Surround51Back)
        );
        let six_point_zero = AudioChannelLayout::speakers([
            AudioChannelPosition::FrontLeft,
            AudioChannelPosition::FrontRight,
            AudioChannelPosition::FrontCenter,
            AudioChannelPosition::BackCenter,
            AudioChannelPosition::SideLeft,
            AudioChannelPosition::SideRight,
        ])
        .expect("6.0 speaker layout");
        assert_eq!(
            map_channel_layout(ffmpeg::ChannelLayout::_6POINT0, 6),
            ChannelLayout::Exact(six_point_zero)
        );
        assert_eq!(
            ChannelLayout::Exact(AudioChannelLayout::Surround51Side).exact_signal_layout(),
            Some(AudioChannelLayout::Surround51Side)
        );
        assert_eq!(
            ChannelLayout::Exact(AudioChannelLayout::Surround51Back).exact_signal_layout(),
            Some(AudioChannelLayout::Surround51Back)
        );
        assert_eq!(
            ChannelLayout::Exact(AudioChannelLayout::Surround71).exact_signal_layout(),
            Some(AudioChannelLayout::Surround71)
        );
        assert_eq!(
            ChannelLayout::Unspecified(12).exact_signal_layout(),
            Some(mondrian_core::AudioChannelLayout::discrete(12).expect("discrete layout"))
        );
        assert_eq!(ChannelLayout::Unsupported(6).exact_signal_layout(), None);
        assert_eq!(
            exact_signal_layout_from_ffmpeg_mask((1_u64 << 0) | (1_u64 << 63), 2),
            None
        );
        assert_eq!(
            exact_signal_layout_from_ffmpeg_mask(1_u64 << 2, 1),
            Some(AudioChannelLayout::Mono)
        );
    }

    #[test]
    fn pcm_wave_without_a_channel_mask_remains_explicitly_unspecified() {
        use std::io::Write;

        for bit_depth in [16u16, 24, 32] {
            let mut file =
                tempfile::Builder::new().suffix(".wav").tempfile().expect("temporary wave");
            let block_align = bit_depth / 8;
            let data_size = u32::from(block_align) * 80;
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&8_000u32.to_le_bytes());
            bytes.extend_from_slice(&(8_000 * u32::from(block_align)).to_le_bytes());
            bytes.extend_from_slice(&block_align.to_le_bytes());
            bytes.extend_from_slice(&bit_depth.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&data_size.to_le_bytes());
            bytes.resize(bytes.len() + data_size as usize, 0);
            file.write_all(&bytes).expect("write wave");
            file.flush().expect("flush wave");
            crate::ffmpeg_runtime::ensure_ffmpeg_initialized(file.path()).expect("ffmpeg init");
            let input = ffmpeg::format::input(file.path()).expect("open wave");
            let stream = input.streams().next().expect("audio stream");
            let context = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                .expect("audio context");
            let decoder = context.decoder().audio().expect("audio decoder");

            let layout = decoder.channel_layout();
            assert!(layout.is_empty());
            assert_eq!(
                map_channel_layout(layout, decoder.channels() as u8),
                ChannelLayout::Unspecified(1)
            );
            let probe = probe_media_info(file.path()).expect("probe wave");
            let audio = probe.primary_audio().expect("audio stream");
            assert_eq!(audio.codec, AudioCodec::Pcm { bit_depth: bit_depth as u8 });
            assert_eq!(audio.bit_depth, bit_depth);
            assert_eq!(audio.channel_layout, ChannelLayout::Unspecified(1));
        }
    }

    #[test]
    fn audio_stream_metadata_normalization_does_not_invent_missing_labels() {
        assert_eq!(
            normalized_stream_metadata(Some("  eng ")),
            Some("eng".to_owned())
        );
        assert_eq!(normalized_stream_metadata(Some("  ")), None);
        assert_eq!(normalized_stream_metadata(None), None);
    }

    const fn raw_q(num: i32, den: i32) -> FfmpegRational {
        FfmpegRational { num, den }
    }

    fn bytes_of<T>(value: &T) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(value).cast::<u8>(),
                std::mem::size_of::<T>(),
            )
        }
    }
}
