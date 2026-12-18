//! Pure export-delivery resolution and admission.
//!
//! This Module is the single policy boundary between Sequence-owned creative
//! output intent and preset-owned encoded representation. UI frontends may
//! call it for early feedback; the queue calls it again against the immutable
//! Timeline Export Snapshot before admitting work.

use crate::image_sequence::resolve_image_sequence_encoding;
use crate::mezzanine::{
    professional_mezzanine_contract, validate_professional_mezzanine_delivery,
    ProfessionalMezzanineDeliveryIssue,
};
use crate::preset::{
    AudioCodecConfig, AudioStemFormat, Av1Profile, Container, ExportAlphaMode,
    ExportArtifactEncoding, ExportChromaSampling, ExportColorTarget, ExportFrameSampling,
    ExportPreset, HevcProfile, ImageSequenceFormat, ProResProfile, ProfessionalDeliveryMetadata,
    ProfessionalDeliveryProfile, Resolution, UncompressedVideoFormat, VideoCodecConfig,
    VideoRateControl,
};
use crate::professional_delivery::resolve_professional_delivery;
use mondrian_core::{
    AudioChannelLayout, ColorEngine, ColorSpace, OutputTransformIntent, ProjectColorEnvironment,
    SignalComplianceContract, SignalLegalizer,
};
use mondrian_timeline::sequence::{
    DeliveryBitDepth, SequenceSettings, StaticHdrMetadataPolicy, VideoRange,
};

/// Stable category for one rejected delivery contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportDeliveryIssueCode {
    /// Output dimensions cannot be represented by the selected signal format.
    InvalidResolution,
    /// Output cadence is not one of the exact supported constant frame rates.
    InvalidFrameRate,
    /// Rate-control values are outside the verified encoder domain.
    InvalidRateControl,
    /// The selected container cannot carry the selected essence.
    UnsupportedContainerCodec,
    /// The selected audio codec cannot be carried by the container.
    UnsupportedContainerAudio,
    /// Codec profile, sample depth, and chroma choices disagree.
    IncompatibleVideoSignal,
    /// Alpha was requested from a codec or container that cannot preserve it.
    UnsupportedAlpha,
    /// The color output cannot be represented safely by this delivery.
    IncompatibleColorOutput,
    /// Authored HDR metadata cannot be lowered by this encoder contract.
    UnsupportedHdrMetadata,
    /// One codec-specific authoring value is invalid.
    InvalidCodecParameter,
    /// One audio-specific authoring value is invalid.
    InvalidAudioParameter,
    /// The exact Sequence layout cannot be lowered by the selected encoder.
    UnsupportedAudioLayout,
}

/// Structured delivery-admission failure shared by product UI and execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDeliveryError {
    /// Stable machine-readable issue category.
    pub code: ExportDeliveryIssueCode,
    /// Specific user-facing explanation.
    pub detail: String,
}

impl ExportDeliveryError {
    fn new(code: ExportDeliveryIssueCode, detail: impl Into<String>) -> Self {
        Self { code, detail: detail.into() }
    }
}

impl std::fmt::Display for ExportDeliveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for ExportDeliveryError {}

/// Fully explicit encoded representation produced by export admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExportColorTarget {
    /// Exact encoded color identity written by the output boundary.
    pub color_space: ColorSpace,
    /// Whether the output boundary performs a rendering/tone-mapping View.
    pub tone_map: bool,
    /// Exact Project-engine transform intent consumed by the renderer.
    pub output_transform: OutputTransformIntent,
}

/// Concrete physical artifact admitted for one export execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedExportArtifactEncoding {
    /// One encoded and muxed media file.
    MediaFile {
        /// Exact mux/container family.
        container: Container,
        /// Exact video encoder contract.
        video: VideoCodecConfig,
        /// Exact audio encoder contract.
        audio: AudioCodecConfig,
    },
    /// One atomically published directory of numbered still frames.
    ImageSequence {
        /// Exact still-image representation for every frame.
        format: ImageSequenceFormat,
    },
    /// One atomically published directory of public Program Output WAV files.
    AudioStems {
        /// Exact shared sample representation.
        format: AudioStemFormat,
    },
    /// One profile-qualified package directory or constrained AS-11 MXF.
    ProfessionalDelivery {
        /// Exact qualified profile.
        profile: ProfessionalDeliveryProfile,
        /// Frozen package metadata.
        metadata: ProfessionalDeliveryMetadata,
    },
}

/// Fully explicit export target admitted before rendering begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExportDeliveryContract {
    /// Exact physical artifact family consumed by execution.
    pub artifact: ResolvedExportArtifactEncoding,
    /// Exact encoded raster size; execution must not normalize it.
    pub resolution: Resolution,
    /// Exact constant encoded frame rate.
    pub frame_rate: mondrian_core::Rational,
    /// Temporal resampling policy applied from the Sequence grid.
    pub frame_sampling: ExportFrameSampling,
    /// Exact codec picture structure resolved for the output cadence.
    pub video_coding: crate::video_encoding::ResolvedVideoCodingStructure,
    /// Exact encoded sample aspect ratio inherited from Sequence Program Output.
    pub sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    /// Exact encoded scan order admitted by the delivery qualification matrix.
    pub field_order: mondrian_core::timeline_data::FieldOrder,
    /// Exact encoded sample depth.
    pub bit_depth: DeliveryBitDepth,
    /// Exact encoded range.
    pub video_range: VideoRange,
    /// Exact encoded chroma representation.
    pub chroma_sampling: ExportChromaSampling,
    /// Exact FFmpeg output pixel format.
    pub pixel_format: &'static str,
    /// Exact creative color target, independent from signal representation.
    pub color_target: ResolvedExportColorTarget,
    /// Exact delivery legalization frozen with the admitted export.
    pub legalizer: SignalLegalizer,
}

/// Resolve and validate one preset against complete Sequence output intent.
///
/// No authoring state is mutated and no implicit codec fallback is permitted.
pub fn resolve_export_delivery(
    preset: &ExportPreset,
    settings: &SequenceSettings,
    color_environment: &ProjectColorEnvironment,
) -> Result<ResolvedExportDeliveryContract, ExportDeliveryError> {
    settings.validate_with_color_environment(color_environment).map_err(|error| {
        ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleColorOutput,
            format!("Sequence Program Output 无效: {error}"),
        )
    })?;
    let artifact = match &preset.artifact {
        ExportArtifactEncoding::MediaFile(media) => {
            validate_rate_control(&media.video)?;
            validate_audio_parameters(&media.audio)?;
            validate_audio_layout(&media.audio, settings.audio_channel_layout)?;
            validate_container(&media.container, &media.video, &media.audio)?;
            ResolvedExportArtifactEncoding::MediaFile {
                container: media.container,
                video: media.video.clone(),
                audio: media.audio.clone(),
            }
        }
        ExportArtifactEncoding::ImageSequence { format } => {
            ResolvedExportArtifactEncoding::ImageSequence { format: *format }
        }
        ExportArtifactEncoding::AudioStems { format } => {
            ResolvedExportArtifactEncoding::AudioStems { format: *format }
        }
        ExportArtifactEncoding::ProfessionalDelivery(output) => {
            ResolvedExportArtifactEncoding::ProfessionalDelivery {
                profile: output.profile,
                metadata: output.metadata.clone(),
            }
        }
    };

    let bit_depth = preset.video_signal.bit_depth.resolve(settings.delivery.bit_depth);
    let video_range = preset.video_signal.range.resolve(settings.delivery.video_range);
    let chroma_sampling = preset.video_signal.chroma_sampling;
    let resolution = preset.resolution.unwrap_or(Resolution {
        width: settings.resolution.width,
        height: settings.resolution.height,
    });
    let frame_rate = preset.frame_rate.resolve(settings.frame_rate);
    if !mondrian_core::Rational::SEQUENCE_FRAME_RATES.contains(&frame_rate) {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidFrameRate,
            format!("不支持的恒定导出帧率: {frame_rate}"),
        ));
    }
    let video_coding = match &preset.artifact {
        ExportArtifactEncoding::MediaFile(media) => {
            crate::video_encoding::resolve_video_coding_structure(
                &media.video,
                media.video_coding,
                frame_rate,
            )
            .map_err(|detail| {
                ExportDeliveryError::new(ExportDeliveryIssueCode::InvalidCodecParameter, detail)
            })?
        }
        ExportArtifactEncoding::ImageSequence { .. } => {
            crate::video_encoding::ResolvedVideoCodingStructure::IntraOnly
        }
        ExportArtifactEncoding::AudioStems { .. } => {
            crate::video_encoding::ResolvedVideoCodingStructure::IntraOnly
        }
        ExportArtifactEncoding::ProfessionalDelivery(_) => {
            crate::video_encoding::ResolvedVideoCodingStructure::IntraOnly
        }
    };

    let sample_aspect_ratio = settings.pixel_aspect_ratio.exact_ratio().ok_or_else(|| {
        ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleColorOutput,
            "Sequence Program Output 像素宽高比未解析",
        )
    })?;

    if !matches!(preset.artifact, ExportArtifactEncoding::AudioStems { .. }) {
        validate_alpha(preset)?;
    }
    let pixel_format = match &preset.artifact {
        ExportArtifactEncoding::MediaFile(media) => {
            resolve_pixel_format(&media.video, preset.alpha_mode, bit_depth, chroma_sampling)?
        }
        ExportArtifactEncoding::ImageSequence { format } => {
            resolve_image_sequence_pixel_format(*format, preset.alpha_mode, chroma_sampling)?
        }
        ExportArtifactEncoding::AudioStems { .. } => "none",
        ExportArtifactEncoding::ProfessionalDelivery(output) => match output.profile {
            ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25
            | ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => "yuv422p10le",
            ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => "xyz12le",
        },
    };
    if !matches!(preset.artifact, ExportArtifactEncoding::AudioStems { .. }) {
        validate_dimensions(resolution, chroma_sampling)?;
    }
    if let ExportArtifactEncoding::MediaFile(media) = &preset.artifact {
        if matches!(
            media.video,
            VideoCodecConfig::ProRes {
                profile: ProResProfile::FourFourFourFour | ProResProfile::FourFourFourFourXq
            }
        ) && bit_depth == DeliveryBitDepth::Twelve
            && video_range != VideoRange::Legal
        {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleVideoSignal,
                "12-bit ProRes 4444/XQ encoder emits legal-range YUV; choose Legal to preserve the encoded signal contract",
            ));
        }
        validate_professional_mezzanine_delivery(
            &media.video,
            media.container,
            resolution,
            frame_rate,
            sample_aspect_ratio,
            bit_depth,
            video_range,
            chroma_sampling,
        )
        .map_err(|error| {
            let code = match error.issue {
                ProfessionalMezzanineDeliveryIssue::Resolution => {
                    ExportDeliveryIssueCode::InvalidResolution
                }
                ProfessionalMezzanineDeliveryIssue::FrameRate => {
                    ExportDeliveryIssueCode::InvalidFrameRate
                }
                ProfessionalMezzanineDeliveryIssue::Signal
                | ProfessionalMezzanineDeliveryIssue::SampleAspectRatio
                | ProfessionalMezzanineDeliveryIssue::Range => {
                    ExportDeliveryIssueCode::IncompatibleVideoSignal
                }
            };
            ExportDeliveryError::new(code, error.detail)
        })?;
    }
    let color_target = resolve_export_color_target(preset, settings, color_environment)?;
    if preset.legalizer.is_active() {
        if matches!(preset.artifact, ExportArtifactEncoding::AudioStems { .. }) {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleColorOutput,
                "audio-only export cannot apply a video-signal legalizer",
            ));
        }
        SignalComplianceContract::normalized_rgb(color_target.color_space).map_err(|error| {
            ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleColorOutput,
                format!("delivery legalizer requires a standardized display signal: {error}"),
            )
        })?;
    }
    validate_color_output(
        preset,
        settings,
        color_environment,
        &color_target,
        bit_depth,
        video_range,
    )?;
    validate_interlaced_delivery(
        preset,
        settings,
        &artifact,
        resolution,
        frame_rate,
        sample_aspect_ratio,
        bit_depth,
        video_range,
        chroma_sampling,
        color_target.color_space,
    )?;
    if let ExportArtifactEncoding::ProfessionalDelivery(output) = &preset.artifact {
        resolve_professional_delivery(
            output,
            resolution,
            frame_rate,
            bit_depth,
            video_range,
            chroma_sampling,
            color_target.color_space,
            settings.audio_channel_layout,
        )
        .map_err(|error| {
            ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleVideoSignal,
                error.to_string(),
            )
        })?;
    }

    Ok(ResolvedExportDeliveryContract {
        artifact,
        resolution,
        frame_rate,
        frame_sampling: preset.frame_sampling,
        video_coding,
        sample_aspect_ratio,
        field_order: settings.field_order,
        bit_depth,
        video_range,
        chroma_sampling,
        pixel_format,
        color_target,
        legalizer: preset.legalizer,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_interlaced_delivery(
    preset: &ExportPreset,
    settings: &SequenceSettings,
    artifact: &ResolvedExportArtifactEncoding,
    resolution: Resolution,
    frame_rate: mondrian_core::Rational,
    sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    bit_depth: DeliveryBitDepth,
    video_range: VideoRange,
    chroma_sampling: ExportChromaSampling,
    color_space: ColorSpace,
) -> Result<(), ExportDeliveryError> {
    use mondrian_core::timeline_data::FieldOrder;

    if settings.field_order == FieldOrder::Progressive {
        return Ok(());
    }

    let qualified_cadence = matches!(
        frame_rate,
        mondrian_core::Rational::FPS_25 | mondrian_core::Rational::FPS_2997
    ) && frame_rate == settings.frame_rate;
    let qualified_signal = resolution.width == 1_920
        && resolution.height == 1_080
        && qualified_cadence
        && settings.field_order == FieldOrder::UpperFirst
        && sample_aspect_ratio.numerator() == sample_aspect_ratio.denominator()
        && bit_depth == DeliveryBitDepth::Ten
        && video_range == VideoRange::Legal
        && chroma_sampling == ExportChromaSampling::Yuv422
        && color_space == ColorSpace::Rec709
        && preset.frame_sampling == ExportFrameSampling::FrameHold
        && preset.alpha_mode == ExportAlphaMode::FlattenBlack
        && !settings.delivery.static_hdr_metadata_policy.writes_authored_metadata();
    let qualified_artifact = matches!(
        artifact,
        ResolvedExportArtifactEncoding::MediaFile {
            container: Container::Mov,
            video: VideoCodecConfig::ProRes {
                profile: ProResProfile::Lt | ProResProfile::Standard | ProResProfile::Hq,
            } | VideoCodecConfig::Uncompressed {
                format: UncompressedVideoFormat::Yuv422Ten,
            },
            ..
        }
    );

    if qualified_signal && qualified_artifact {
        Ok(())
    } else {
        Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleVideoSignal,
            "交错输出当前仅资格化 1920x1080、25 或 30000/1001 fps、TFF、方形像素、Rec.709 Legal、10-bit 4:2:2、Frame Hold、无 alpha 的 MOV ProRes 422 LT/422/HQ 或 v210 软件交付",
        ))
    }
}

fn resolve_export_color_target(
    preset: &ExportPreset,
    settings: &SequenceSettings,
    color_environment: &ProjectColorEnvironment,
) -> Result<ResolvedExportColorTarget, ExportDeliveryError> {
    match preset.color_target {
        ExportColorTarget::FollowSequence => {
            let context =
                settings.root_program_color_context(color_environment).map_err(|error| {
                    ExportDeliveryError::new(
                        ExportDeliveryIssueCode::IncompatibleColorOutput,
                        format!("Sequence Program Output context invalid: {error}"),
                    )
                })?;
            let color_space = context.output_color_space().color().ok_or_else(|| {
                ExportDeliveryError::new(
                    ExportDeliveryIssueCode::IncompatibleColorOutput,
                    "Sequence Program Output 必须是可编码色彩空间",
                )
            })?;
            Ok(ResolvedExportColorTarget {
                color_space,
                tone_map: context.output_tone_map(),
                output_transform: context.output_transform().clone(),
            })
        }
        ExportColorTarget::Colorimetric(color_space) => {
            validate_explicit_export_color_space(preset, color_space)?;
            Ok(ResolvedExportColorTarget {
                color_space,
                tone_map: false,
                output_transform: OutputTransformIntent::Colorimetric,
            })
        }
        ExportColorTarget::RenderingView(color_space) => {
            if !color_space.is_display_referred() {
                return Err(ExportDeliveryError::new(
                    ExportDeliveryIssueCode::IncompatibleColorOutput,
                    "Rendering View 导出目标必须是显示或交付色彩空间；Log 中间格式应使用 Colorimetric",
                ));
            }
            let output_transform = match color_environment.engine() {
                ColorEngine::MondrianStandard { package } => {
                    OutputTransformIntent::mondrian_standard_package(*package)
                }
                ColorEngine::Aces { preset } => OutputTransformIntent::aces_preset(*preset),
                ColorEngine::CustomOcio { .. } => {
                    OutputTransformIntent::CustomOcio { output_color_space: color_space }
                }
            };
            let resolved_view = output_transform
                .resolve_display_view(color_space, color_environment.engine())
                .map_err(|detail| {
                    ExportDeliveryError::new(
                        ExportDeliveryIssueCode::IncompatibleColorOutput,
                        detail.to_string(),
                    )
                })?;
            if resolved_view.is_none() {
                return Err(ExportDeliveryError::new(
                    ExportDeliveryIssueCode::IncompatibleColorOutput,
                    format!("Project 色彩引擎没有可用于 {color_space:?} 的 Rendering View"),
                ));
            }
            Ok(ResolvedExportColorTarget { color_space, tone_map: true, output_transform })
        }
    }
}

fn validate_explicit_export_color_space(
    preset: &ExportPreset,
    color_space: ColorSpace,
) -> Result<(), ExportDeliveryError> {
    if color_space.is_display_referred()
        || color_space.encoding().is_scene_log()
        || ((preset.image_sequence_format().is_some()
            || matches!(
                preset.professional_delivery().map(|output| output.profile),
                Some(ProfessionalDeliveryProfile::SmpteDcp2kFlat24)
            ))
            && color_space.is_scene_linear())
    {
        return Ok(());
    }
    Err(ExportDeliveryError::new(
        ExportDeliveryIssueCode::IncompatibleColorOutput,
        "显式导出目标必须是显示/交付色彩空间、受支持的 Camera Log，或图像 Master 的 scene-linear 空间",
    ))
}

fn validate_rate_control(codec: &VideoCodecConfig) -> Result<(), ExportDeliveryError> {
    let (name, max_crf, rate_control) = match codec {
        VideoCodecConfig::H264 { rate_control, .. } => ("H.264", 51, rate_control),
        VideoCodecConfig::Hevc { rate_control, .. } => ("HEVC", 51, rate_control),
        VideoCodecConfig::Av1 { rate_control, .. } => ("AV1", 63, rate_control),
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => return Ok(()),
    };
    validate_rate_control_values(name, max_crf, *rate_control)
}

fn validate_rate_control_values(
    codec: &str,
    max_crf: u8,
    rate_control: VideoRateControl,
) -> Result<(), ExportDeliveryError> {
    if rate_control.crf > max_crf {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidRateControl,
            format!(
                "{codec} CRF 必须在 0..={max_crf}，当前为 {}",
                rate_control.crf
            ),
        ));
    }
    match (
        rate_control.max_bitrate_kbps,
        rate_control.buffer_size_kbits,
    ) {
        (None, None) => Ok(()),
        (Some(max_bitrate), Some(buffer_size)) if max_bitrate > 0 && buffer_size > 0 => Ok(()),
        _ => Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidRateControl,
            format!("{codec} 受限质量模式必须同时提供非零 max bitrate 与 VBV buffer"),
        )),
    }
}

fn validate_audio_parameters(audio: &AudioCodecConfig) -> Result<(), ExportDeliveryError> {
    let valid = match audio {
        AudioCodecConfig::Disabled => true,
        AudioCodecConfig::Aac { bitrate_kbps } | AudioCodecConfig::Mp3 { bitrate_kbps } => {
            *bitrate_kbps > 0
        }
        AudioCodecConfig::Pcm { bit_depth } => matches!(bit_depth, 16 | 24 | 32),
    };
    if valid {
        Ok(())
    } else {
        Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidAudioParameter,
            "音频编码参数不在已验证范围内",
        ))
    }
}

/// Canonical FFmpeg name for one explicitly supported encoded audio layout.
///
/// Custom speaker sets and Discrete buses remain representable inside the DSP
/// core, but export must not guess an encoded channel order from their extent.
pub(crate) const fn ffmpeg_audio_channel_layout(
    layout: AudioChannelLayout,
) -> Option<&'static str> {
    match layout {
        AudioChannelLayout::Mono => Some("mono"),
        AudioChannelLayout::Stereo => Some("stereo"),
        AudioChannelLayout::Front30 => Some("3.0"),
        AudioChannelLayout::Front31 => Some("3.1"),
        AudioChannelLayout::Surround51Side => Some("5.1(side)"),
        AudioChannelLayout::Surround51Back => Some("5.1"),
        AudioChannelLayout::Surround71 => Some("7.1"),
        AudioChannelLayout::Speakers(_) | AudioChannelLayout::Discrete(_) => None,
    }
}

fn validate_audio_layout(
    audio: &AudioCodecConfig,
    layout: AudioChannelLayout,
) -> Result<(), ExportDeliveryError> {
    let supported = match audio {
        AudioCodecConfig::Disabled => true,
        AudioCodecConfig::Mp3 { .. } => {
            matches!(
                layout,
                AudioChannelLayout::Mono | AudioChannelLayout::Stereo
            )
        }
        AudioCodecConfig::Aac { .. } => {
            // FFmpeg's native AAC encoder publishes 3.1 with an unknown layout.
            layout != AudioChannelLayout::Front31 && ffmpeg_audio_channel_layout(layout).is_some()
        }
        AudioCodecConfig::Pcm { .. } => ffmpeg_audio_channel_layout(layout).is_some(),
    };
    if supported {
        Ok(())
    } else {
        Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::UnsupportedAudioLayout,
            format!(
                "音频编码 {:?} 无法显式承载 Sequence 布局 {layout}；请选择可证明的布局或编码",
                audio
            ),
        ))
    }
}

fn validate_container(
    container: &Container,
    video: &VideoCodecConfig,
    audio: &AudioCodecConfig,
) -> Result<(), ExportDeliveryError> {
    if let Some(contract) = professional_mezzanine_contract(video) {
        if contract.supports_container(*container) {
            if *container == Container::Mxf && !matches!(audio, AudioCodecConfig::Disabled) {
                return Err(ExportDeliveryError::new(
                    ExportDeliveryIssueCode::UnsupportedContainerAudio,
                    "当前专业 MXF Adapter 不保留可独立验证的 PCM channel-layout identity；请选择无音频 MXF 或 MOV + PCM",
                ));
            }
            return validate_container_audio(container, audio);
        }
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::UnsupportedContainerCodec,
            "所选容器不支持该专业中间编码合同",
        ));
    }
    let video_supported = match container {
        Container::Mp4 => matches!(
            video,
            VideoCodecConfig::H264 { .. }
                | VideoCodecConfig::Hevc { .. }
                | VideoCodecConfig::Av1 { .. }
        ),
        Container::Mov => matches!(
            video,
            VideoCodecConfig::H264 { .. }
                | VideoCodecConfig::Hevc { .. }
                | VideoCodecConfig::ProRes { .. }
        ),
        Container::Mkv => matches!(
            video,
            VideoCodecConfig::H264 { .. }
                | VideoCodecConfig::Hevc { .. }
                | VideoCodecConfig::Av1 { .. }
        ),
        Container::Mxf => matches!(video, VideoCodecConfig::ProRes { .. }),
        Container::Webm => matches!(video, VideoCodecConfig::Av1 { .. }),
        Container::Gif => matches!(video, VideoCodecConfig::Gif { .. }),
    };
    if !video_supported {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::UnsupportedContainerCodec,
            "所选容器不支持该视频编码合同",
        ));
    }

    validate_container_audio(container, audio)
}

fn validate_container_audio(
    container: &Container,
    audio: &AudioCodecConfig,
) -> Result<(), ExportDeliveryError> {
    // The current Matroska PCM mux/demux path preserves only channel count,
    // not speaker identity (including the distinction between the two 5.1
    // layouts). Do not admit a delivery that cannot pass exact layout QC.
    if *container == Container::Mkv && matches!(audio, AudioCodecConfig::Pcm { .. }) {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::UnsupportedContainerAudio,
            "当前 Matroska PCM Adapter 不保留可独立验证的 channel-layout identity；请选择 MOV + PCM",
        ));
    }
    let audio_supported = match container {
        Container::Mp4 => matches!(
            audio,
            AudioCodecConfig::Disabled
                | AudioCodecConfig::Aac { .. }
                | AudioCodecConfig::Mp3 { .. }
        ),
        Container::Mov | Container::Mkv => true,
        Container::Mxf => {
            matches!(
                audio,
                AudioCodecConfig::Disabled | AudioCodecConfig::Pcm { .. }
            )
        }
        Container::Webm | Container::Gif => matches!(audio, AudioCodecConfig::Disabled),
    };
    if !audio_supported {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::UnsupportedContainerAudio,
            "所选容器不支持该音频编码合同",
        ));
    }
    Ok(())
}

fn resolve_pixel_format(
    codec: &VideoCodecConfig,
    alpha_mode: ExportAlphaMode,
    bit_depth: DeliveryBitDepth,
    chroma: ExportChromaSampling,
) -> Result<&'static str, ExportDeliveryError> {
    if let Some(contract) = professional_mezzanine_contract(codec) {
        if bit_depth == contract.bit_depth
            && chroma == contract.chroma_sampling
            && alpha_mode == ExportAlphaMode::FlattenBlack
        {
            return Ok(contract.output_pixel_format);
        }
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleVideoSignal,
            "professional mezzanine profile、位深、色度采样与 Alpha 设置不匹配",
        ));
    }
    let pixel_format = match codec {
        VideoCodecConfig::H264 { profile: crate::preset::H264Profile::High, .. }
            if bit_depth == DeliveryBitDepth::Eight && chroma == ExportChromaSampling::Yuv420 =>
        {
            "yuv420p"
        }
        VideoCodecConfig::Hevc { profile: HevcProfile::Main, .. }
            if bit_depth == DeliveryBitDepth::Eight && chroma == ExportChromaSampling::Yuv420 =>
        {
            "yuv420p"
        }
        VideoCodecConfig::Hevc { profile: HevcProfile::Main10, .. }
            if bit_depth == DeliveryBitDepth::Ten && chroma == ExportChromaSampling::Yuv420 =>
        {
            "yuv420p10le"
        }
        VideoCodecConfig::Av1 { profile: Av1Profile::Main, .. }
            if bit_depth == DeliveryBitDepth::Eight && chroma == ExportChromaSampling::Yuv420 =>
        {
            "yuv420p"
        }
        VideoCodecConfig::Av1 { profile: Av1Profile::Main, .. }
            if bit_depth == DeliveryBitDepth::Ten && chroma == ExportChromaSampling::Yuv420 =>
        {
            "yuv420p10le"
        }
        VideoCodecConfig::ProRes {
            profile:
                ProResProfile::Proxy | ProResProfile::Lt | ProResProfile::Standard | ProResProfile::Hq,
        } if bit_depth == DeliveryBitDepth::Ten
            && chroma == ExportChromaSampling::Yuv422
            && alpha_mode == ExportAlphaMode::FlattenBlack =>
        {
            "yuv422p10le"
        }
        VideoCodecConfig::ProRes { profile }
            if profile.is_4444()
                && bit_depth == DeliveryBitDepth::Twelve
                && chroma == ExportChromaSampling::Yuv444 =>
        {
            if alpha_mode == ExportAlphaMode::Preserve {
                "yuva444p12le"
            } else {
                "yuv444p12le"
            }
        }
        VideoCodecConfig::Gif { colors, .. }
            if (2..=256).contains(colors)
                && bit_depth == DeliveryBitDepth::Eight
                && chroma == ExportChromaSampling::Rgb
                && alpha_mode == ExportAlphaMode::FlattenBlack =>
        {
            "rgb8"
        }
        VideoCodecConfig::Gif { colors, .. } if !(2..=256).contains(colors) => {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::InvalidCodecParameter,
                "GIF 调色板颜色数必须在 2..=256",
            ));
        }
        VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. } => unreachable!("handled above"),
        _ => {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleVideoSignal,
                "codec profile、位深、色度采样与 Alpha 设置不构成受支持的编码合同",
            ));
        }
    };
    Ok(pixel_format)
}

fn resolve_image_sequence_pixel_format(
    format: ImageSequenceFormat,
    alpha_mode: ExportAlphaMode,
    chroma: ExportChromaSampling,
) -> Result<&'static str, ExportDeliveryError> {
    if chroma != ExportChromaSampling::Rgb {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleVideoSignal,
            "图像序列 Master 仅支持 RGB/RGBA，不接受 YUV 色度采样",
        ));
    }
    resolve_image_sequence_encoding(format, alpha_mode)
        .map(|contract| contract.output_pixel_format)
        .map_err(|detail| {
            ExportDeliveryError::new(ExportDeliveryIssueCode::IncompatibleVideoSignal, detail)
        })
}

fn validate_dimensions(
    resolution: Resolution,
    chroma: ExportChromaSampling,
) -> Result<(), ExportDeliveryError> {
    if !(SequenceSettings::MIN_WIDTH..=SequenceSettings::MAX_WIDTH).contains(&resolution.width)
        || !(SequenceSettings::MIN_HEIGHT..=SequenceSettings::MAX_HEIGHT)
            .contains(&resolution.height)
    {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidResolution,
            format!(
                "导出尺寸不受支持: {}x{}",
                resolution.width, resolution.height
            ),
        ));
    }
    let requires_even_width = matches!(
        chroma,
        ExportChromaSampling::Yuv420 | ExportChromaSampling::Yuv422
    );
    let requires_even_height = chroma == ExportChromaSampling::Yuv420;
    if requires_even_width && !resolution.width.is_multiple_of(2) {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidResolution,
            "4:2:0/4:2:2 导出宽度必须为偶数；系统不会静默裁切",
        ));
    }
    if requires_even_height && !resolution.height.is_multiple_of(2) {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::InvalidResolution,
            "4:2:0 导出高度必须为偶数；系统不会静默裁切",
        ));
    }
    Ok(())
}

fn validate_alpha(preset: &ExportPreset) -> Result<(), ExportDeliveryError> {
    if preset.alpha_mode == ExportAlphaMode::FlattenBlack {
        return Ok(());
    }
    let supported = match &preset.artifact {
        ExportArtifactEncoding::MediaFile(media) => matches!(
            (&media.container, &media.video),
            (Container::Mov, VideoCodecConfig::ProRes { profile }) if profile.is_4444()
        ),
        ExportArtifactEncoding::ImageSequence { format } => {
            resolve_image_sequence_encoding(*format, ExportAlphaMode::Preserve).is_ok()
        }
        ExportArtifactEncoding::AudioStems { .. } => false,
        ExportArtifactEncoding::ProfessionalDelivery(_) => false,
    };
    if supported {
        return Ok(());
    }
    Err(ExportDeliveryError::new(
        ExportDeliveryIssueCode::UnsupportedAlpha,
        "所选编码表示不能保留 Straight Alpha；请选择 MOV + ProRes 4444/4444 XQ，或支持 Alpha 的 PNG/EXR/TIFF 图像序列 Master",
    ))
}

fn validate_color_output(
    preset: &ExportPreset,
    settings: &SequenceSettings,
    color_environment: &ProjectColorEnvironment,
    color_target: &ResolvedExportColorTarget,
    bit_depth: DeliveryBitDepth,
    video_range: VideoRange,
) -> Result<(), ExportDeliveryError> {
    let output = color_target.color_space;
    let write_static_hdr = matches!(
        settings.delivery.static_hdr_metadata_policy,
        StaticHdrMetadataPolicy::WriteAuthored
    );

    let image_format = preset.image_sequence_format();
    let high_precision_image =
        image_format.is_some_and(|format| format != ImageSequenceFormat::Png8);
    if output.encoding().is_scene_log() && !high_precision_image {
        if bit_depth == DeliveryBitDepth::Eight {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleColorOutput,
                "Camera log 输出需要 10-bit 或更高位深",
            ));
        }
        let professional_log = preset.media_file().is_some_and(|media| {
            matches!(
                (&media.container, &media.video),
                (
                    Container::Mov | Container::Mxf,
                    VideoCodecConfig::ProRes { .. }
                )
            ) || professional_mezzanine_contract(&media.video)
                .is_some_and(|contract| contract.bit_depth != DeliveryBitDepth::Eight)
        });
        if !professional_log {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleColorOutput,
                "Camera log 输出仅支持已验证的 10-bit 以上专业中间格式",
            ));
        }
    }

    if output.is_hdr() && bit_depth == DeliveryBitDepth::Eight {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleColorOutput,
            "PQ/HLG HDR 输出不能使用 8-bit 编码",
        ));
    }
    if preset
        .media_file()
        .is_some_and(|media| matches!(media.video, VideoCodecConfig::H264 { .. }))
        && output.is_hdr()
    {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleColorOutput,
            "当前 H.264 High 8-bit 合同仅支持 SDR；HDR 请使用 HEVC Main10",
        ));
    }
    if preset
        .media_file()
        .is_some_and(|media| matches!(media.video, VideoCodecConfig::Gif { .. }))
        && (output != ColorSpace::Srgb
            || bit_depth != DeliveryBitDepth::Eight
            || video_range != VideoRange::Full)
    {
        return Err(ExportDeliveryError::new(
            ExportDeliveryIssueCode::IncompatibleColorOutput,
            "GIF 不携带可靠视频色彩标签，仅允许显式 sRGB / 8-bit / Full 输出",
        ));
    }

    if let Some(format) = image_format {
        if video_range != VideoRange::Full {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleColorOutput,
                "图像序列 Master 必须使用 Full range",
            ));
        }
        match format {
            ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16
                if output != ColorSpace::Srgb =>
            {
                return Err(ExportDeliveryError::new(
                    ExportDeliveryIssueCode::IncompatibleColorOutput,
                    "PNG 图像序列当前仅允许显式 sRGB 输出",
                ));
            }
            ImageSequenceFormat::OpenExrHalf
            | ImageSequenceFormat::OpenExrFloat
            | ImageSequenceFormat::TiffFloat
                if !output.is_scene_linear() =>
            {
                return Err(ExportDeliveryError::new(
                    ExportDeliveryIssueCode::IncompatibleColorOutput,
                    "Float image master requires an explicit scene-linear color target",
                ));
            }
            _ => {}
        }
        if matches!(
            format,
            ImageSequenceFormat::OpenExrHalf
                | ImageSequenceFormat::OpenExrFloat
                | ImageSequenceFormat::TiffFloat
        ) && preset.legalizer.is_active()
        {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::IncompatibleColorOutput,
                "Float image master cannot enable normalized delivery legalization",
            ));
        }
    }

    if write_static_hdr {
        if !output.is_hdr() {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                "只有 HDR 输出色彩空间可以写入静态 HDR metadata",
            ));
        }
        if !preset.media_file().is_some_and(|media| {
            matches!(
                media.video,
                VideoCodecConfig::Hevc { profile: HevcProfile::Main10, .. }
            )
        }) {
            return Err(ExportDeliveryError::new(
                ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                "静态 HDR metadata 当前仅由 HEVC Main10/libx265 后端写入",
            ));
        }
        let mastering = settings.delivery.hdr_mastering_display.as_ref().ok_or_else(|| {
            ExportDeliveryError::new(
                ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                "写入静态 HDR metadata 需要 SMPTE ST 2086 母版显示元数据",
            )
        })?;
        mastering.validate().map_err(|error| {
            ExportDeliveryError::new(
                ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                format!("SMPTE ST 2086 母版显示元数据无效: {error}"),
            )
        })?;
        let content_light = settings.delivery.hdr_content_light.ok_or_else(|| {
            ExportDeliveryError::new(
                ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                "写入静态 HDR metadata 需要 MaxCLL/MaxFALL 内容光级别元数据",
            )
        })?;
        content_light.validate().map_err(|error| {
            ExportDeliveryError::new(
                ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                format!("MaxCLL/MaxFALL 内容光级别元数据无效: {error}"),
            )
        })?;

        let engine = color_environment.engine();
        if let ColorEngine::MondrianStandard { package } = engine {
            let target = mondrian_core::mondrian_standard_output_target_contract_for_package(
                *package, output,
            )
            .map_err(|detail| {
                ExportDeliveryError::new(ExportDeliveryIssueCode::IncompatibleColorOutput, detail)
            })?;
            if content_light.max_content_light_level > target.nominal_peak_nits {
                return Err(ExportDeliveryError::new(
                    ExportDeliveryIssueCode::UnsupportedHdrMetadata,
                    format!(
                        "Mondrian Standard {:?} View 峰值为 {} nit，但 MaxCLL 声明 {} nit",
                        output, target.nominal_peak_nits, content_light.max_content_light_level
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::{
        AvcIntraClass, EncodedMediaOutput, ExportParameter, ExportVideoSignal, H264Profile,
        VideoRateControl,
    };

    fn qualified_interlaced_prores_preset(profile: ProResProfile) -> ExportPreset {
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        let media = preset.media_file_mut().expect("media preset");
        media.container = Container::Mov;
        media.video = VideoCodecConfig::ProRes { profile };
        media.video_coding = crate::video_encoding::VideoCodingStructure::IntraOnly;
        preset.video_signal = ExportVideoSignal {
            bit_depth: ExportParameter::Explicit(DeliveryBitDepth::Ten),
            range: ExportParameter::Explicit(VideoRange::Legal),
            chroma_sampling: ExportChromaSampling::Yuv422,
        };
        preset
    }

    fn qualified_interlaced_settings() -> SequenceSettings {
        SequenceSettings {
            frame_rate: mondrian_core::Rational::FPS_25,
            field_order: mondrian_core::timeline_data::FieldOrder::UpperFirst,
            ..SequenceSettings::default()
        }
    }

    #[test]
    fn qualified_1080i25_422_rows_are_admitted() {
        let settings = qualified_interlaced_settings();
        for profile in [
            ProResProfile::Lt,
            ProResProfile::Standard,
            ProResProfile::Hq,
        ] {
            let contract = resolve_export_delivery(
                &qualified_interlaced_prores_preset(profile),
                &settings,
                &ProjectColorEnvironment::default(),
            )
            .unwrap_or_else(|error| panic!("qualified {profile:?} row failed: {error}"));
            assert_eq!(
                contract.field_order,
                mondrian_core::timeline_data::FieldOrder::UpperFirst
            );
            assert_eq!(contract.pixel_format, "yuv422p10le");
        }

        let mut v210 = qualified_interlaced_prores_preset(ProResProfile::Hq);
        v210.media_file_mut().expect("media preset").video =
            VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::Yuv422Ten };
        let contract =
            resolve_export_delivery(&v210, &settings, &ProjectColorEnvironment::default())
                .expect("qualified v210 row");
        assert_eq!(contract.pixel_format, "yuv422p10le");
    }

    #[test]
    fn interlaced_delivery_rejects_unqualified_codec_and_artifact_families() {
        let settings = qualified_interlaced_settings();
        for preset in [
            ExportPreset::h264_aac_sdr_1080p(),
            ExportPreset::hevc_main10_aac(),
            ExportPreset::png16_sequence(),
            ExportPreset::prores_4444_alpha(),
        ] {
            let error =
                resolve_export_delivery(&preset, &settings, &ProjectColorEnvironment::default())
                    .expect_err("unqualified interlaced output must fail closed");
            assert!(matches!(
                error.code,
                ExportDeliveryIssueCode::IncompatibleVideoSignal
                    | ExportDeliveryIssueCode::UnsupportedAlpha
            ));
        }
    }

    #[test]
    fn interlaced_delivery_rejects_bottom_first_and_progressive_cadence_conversion() {
        let preset = qualified_interlaced_prores_preset(ProResProfile::Hq);
        let mut settings = qualified_interlaced_settings();
        settings.field_order = mondrian_core::timeline_data::FieldOrder::LowerFirst;
        assert!(
            resolve_export_delivery(&preset, &settings, &ProjectColorEnvironment::default())
                .is_err()
        );

        settings.field_order = mondrian_core::timeline_data::FieldOrder::UpperFirst;
        let mut cadence_conversion = preset;
        cadence_conversion.frame_rate =
            ExportParameter::Explicit(mondrian_core::Rational::FPS_2997);
        assert!(resolve_export_delivery(
            &cadence_conversion,
            &settings,
            &ProjectColorEnvironment::default()
        )
        .is_err());
    }

    #[test]
    fn h264_sdr_preset_resolves_without_using_ten_bit_sequence_default() {
        let settings = SequenceSettings::default();
        let contract = resolve_export_delivery(
            &ExportPreset::h264_aac_sdr_1080p(),
            &settings,
            &ProjectColorEnvironment::default(),
        )
        .expect("explicit preset signal should resolve");

        assert_eq!(contract.bit_depth, DeliveryBitDepth::Eight);
        assert_eq!(contract.video_range, VideoRange::Legal);
        assert_eq!(contract.pixel_format, "yuv420p");
    }

    #[test]
    fn professional_builtin_presets_resolve_exact_delivery_contracts() {
        let cases = [
            (
                ExportPreset::dnxhr_hqx_intermediate(),
                Container::Mov,
                "yuv422p10le",
            ),
            (
                ExportPreset::avc_intra_100_intermediate(),
                Container::Mxf,
                "yuv422p10le",
            ),
            (
                ExportPreset::uncompressed_v210_master(),
                Container::Mov,
                "yuv422p10le",
            ),
            (
                ExportPreset::uncompressed_r210_master(),
                Container::Mov,
                "gbrp10le",
            ),
        ];
        for (preset, container, pixel_format) in cases {
            let contract = resolve_export_delivery(
                &preset,
                &SequenceSettings::default(),
                &ProjectColorEnvironment::default(),
            )
            .unwrap_or_else(|error| panic!("{} did not resolve: {error}", preset.name));
            assert_eq!(contract.pixel_format, pixel_format);
            assert_eq!(
                contract.video_coding,
                crate::video_encoding::ResolvedVideoCodingStructure::IntraOnly
            );
            assert!(matches!(
                contract.artifact,
                ResolvedExportArtifactEncoding::MediaFile { container: actual, .. }
                    if actual == container
            ));
        }
    }

    #[test]
    fn twelve_bit_prores_alpha_rejects_full_range_before_encoding() {
        let settings = SequenceSettings::default();
        let mut preset = ExportPreset::prores_4444_alpha();
        let legal =
            resolve_export_delivery(&preset, &settings, &ProjectColorEnvironment::default())
                .expect("built-in 12-bit ProRes legal range");
        assert_eq!(legal.video_range, VideoRange::Legal);

        preset.video_signal.range = crate::preset::ExportParameter::Explicit(VideoRange::Full);
        let error =
            resolve_export_delivery(&preset, &settings, &ProjectColorEnvironment::default())
                .expect_err("encoder cannot emit full-range 12-bit ProRes YUV");
        assert_eq!(error.code, ExportDeliveryIssueCode::IncompatibleVideoSignal);
    }

    #[test]
    fn professional_mxf_rejects_unverifiable_pcm_layout_before_execution() {
        let mut preset = ExportPreset::avc_intra_100_intermediate();
        let media = preset.media_file_mut().expect("media preset");
        media.video = VideoCodecConfig::AvcIntra { class: AvcIntraClass::Class200 };
        media.audio = AudioCodecConfig::Pcm { bit_depth: 24 };

        let error = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect_err("MXF PCM layout cannot be independently proven");
        assert_eq!(
            error.code,
            ExportDeliveryIssueCode::UnsupportedContainerAudio
        );
    }

    #[test]
    fn hevc_main10_preset_rejects_accidental_eight_bit_override() {
        let mut preset = ExportPreset::hevc_main10_aac();
        preset.video_signal.bit_depth = ExportParameter::Explicit(DeliveryBitDepth::Eight);

        let error = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect_err("Main10 and 8-bit must not be silently reconciled");

        assert_eq!(error.code, ExportDeliveryIssueCode::IncompatibleVideoSignal);
    }

    #[test]
    fn png_sequence_resolves_to_intra_rgba_without_audio_or_container() {
        let contract = resolve_export_delivery(
            &ExportPreset::png_sequence(),
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect("typed PNG sequence should resolve");

        assert!(matches!(
            contract.artifact,
            ResolvedExportArtifactEncoding::ImageSequence { format: ImageSequenceFormat::Png8 }
        ));
        assert_eq!(contract.pixel_format, "rgba");
        assert_eq!(
            contract.video_coding,
            crate::video_encoding::ResolvedVideoCodingStructure::IntraOnly
        );
        assert_eq!(contract.color_target.color_space, ColorSpace::Srgb);
    }

    #[test]
    fn high_precision_image_master_presets_resolve_exact_representations() {
        let cases = [
            (
                ExportPreset::png16_sequence(),
                ImageSequenceFormat::Png16,
                "rgba64be",
            ),
            (
                ExportPreset::open_exr_half_sequence(),
                ImageSequenceFormat::OpenExrHalf,
                "gbrapf32le",
            ),
            (
                ExportPreset::open_exr_float_sequence(),
                ImageSequenceFormat::OpenExrFloat,
                "gbrapf32le",
            ),
            (
                ExportPreset::dpx16_sequence(),
                ImageSequenceFormat::Dpx16,
                "rgb48be",
            ),
            (
                ExportPreset::tiff16_sequence(),
                ImageSequenceFormat::Tiff16,
                "rgba64le",
            ),
            (
                ExportPreset::tiff_float_sequence(),
                ImageSequenceFormat::TiffFloat,
                "rgbaf32-native",
            ),
        ];

        for (preset, expected_format, expected_pixel_format) in cases {
            let contract = resolve_export_delivery(
                &preset,
                &SequenceSettings::default(),
                &ProjectColorEnvironment::default(),
            )
            .unwrap_or_else(|error| panic!("{expected_format:?} did not resolve: {error}"));
            assert_eq!(
                contract.artifact,
                ResolvedExportArtifactEncoding::ImageSequence { format: expected_format }
            );
            assert_eq!(contract.pixel_format, expected_pixel_format);
            assert_eq!(contract.video_range, VideoRange::Full);
            assert_eq!(contract.chroma_sampling, ExportChromaSampling::Rgb);
        }
    }

    #[test]
    fn audio_stems_select_all_program_outputs_without_video_encoding() {
        let preset = ExportPreset::audio_stems_pcm24();
        assert_eq!(
            preset.audio_program_selection(),
            crate::preset::ExportAudioProgramSelection::All
        );
        let contract = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect("typed audio stems should resolve");
        assert!(matches!(
            contract.artifact,
            ResolvedExportArtifactEncoding::AudioStems { format: AudioStemFormat::WavePcm24 }
        ));
        assert_eq!(contract.pixel_format, "none");
    }

    #[test]
    fn follow_sequence_values_are_resolved_before_execution() {
        let mut settings = SequenceSettings::default();
        settings.delivery.bit_depth = DeliveryBitDepth::Eight;
        settings.delivery.video_range = VideoRange::Full;
        let preset = ExportPreset {
            name: "follow".to_owned(),
            artifact: ExportArtifactEncoding::MediaFile(EncodedMediaOutput {
                container: Container::Mp4,
                video: VideoCodecConfig::H264 {
                    profile: H264Profile::High,
                    rate_control: VideoRateControl::constant_quality(18),
                },
                audio: AudioCodecConfig::Aac { bitrate_kbps: 192 },
                video_coding: crate::video_encoding::VideoCodingStructure::h26x_delivery(),
            }),
            resolution: None,
            frame_rate: ExportParameter::FollowSequence,
            frame_sampling: ExportFrameSampling::FrameHold,
            video_signal: ExportVideoSignal::default(),
            alpha_mode: ExportAlphaMode::FlattenBlack,
            color_target: crate::preset::ExportColorTarget::FollowSequence,
            legalizer: SignalLegalizer::Off,
        };

        let contract =
            resolve_export_delivery(&preset, &settings, &ProjectColorEnvironment::default())
                .expect("sequence defaults should resolve to a concrete contract");
        assert_eq!(contract.bit_depth, DeliveryBitDepth::Eight);
        assert_eq!(contract.video_range, VideoRange::Full);
        assert_eq!(contract.frame_rate, settings.frame_rate);
        assert_eq!(contract.frame_sampling, ExportFrameSampling::FrameHold);
    }

    #[test]
    fn delivery_freezes_explicit_legalizer_and_rejects_audio_only_use() {
        let settings = SequenceSettings::default();
        let environment = ProjectColorEnvironment::default();
        let mut video = ExportPreset::h264_aac_sdr_1080p();
        video.legalizer = SignalLegalizer::ClampRgb;
        let resolved = resolve_export_delivery(&video, &settings, &environment)
            .expect("display delivery legalizer");
        assert_eq!(resolved.legalizer, SignalLegalizer::ClampRgb);

        let mut audio = ExportPreset::audio_stems_pcm24();
        audio.legalizer = SignalLegalizer::ClampRgb;
        let error = resolve_export_delivery(&audio, &settings, &environment)
            .expect_err("audio-only output has no video signal to legalize");
        assert_eq!(error.code, ExportDeliveryIssueCode::IncompatibleColorOutput);
    }

    #[test]
    fn legacy_preset_without_legalizer_defaults_to_off() {
        let mut value =
            serde_json::to_value(ExportPreset::h264_aac_sdr_1080p()).expect("serialize preset");
        value.as_object_mut().expect("preset object").remove("legalizer");
        let decoded: ExportPreset = serde_json::from_value(value).expect("legacy preset");
        assert_eq!(decoded.legalizer, SignalLegalizer::Off);
    }

    #[test]
    fn explicit_output_frame_rate_is_resolved_before_execution() {
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        preset.frame_rate = ExportParameter::Explicit(mondrian_core::Rational::FPS_2997);

        let contract = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect("supported exact cadence should resolve");

        assert_eq!(contract.frame_rate, mondrian_core::Rational::FPS_2997);
    }

    #[test]
    fn unsupported_output_frame_rate_fails_closed() {
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        preset.frame_rate = ExportParameter::Explicit(mondrian_core::Rational::new(48, 1));

        let error = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect_err("unsupported cadence must not reach the encoder");

        assert_eq!(error.code, ExportDeliveryIssueCode::InvalidFrameRate);
    }

    #[test]
    fn audio_layout_admission_is_codec_specific_and_fail_closed() {
        let environment = ProjectColorEnvironment::default();
        let mut settings = SequenceSettings {
            audio_channel_layout: AudioChannelLayout::Surround71,
            ..SequenceSettings::default()
        };
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        resolve_export_delivery(&preset, &settings, &environment)
            .expect("AAC admits an explicit 7.1 lowering");
        settings.audio_channel_layout = AudioChannelLayout::Front31;
        let error = resolve_export_delivery(&preset, &settings, &environment)
            .expect_err("AAC cannot publish an exact 3.1 layout");
        assert_eq!(error.code, ExportDeliveryIssueCode::UnsupportedAudioLayout);

        settings.audio_channel_layout = AudioChannelLayout::Surround71;
        preset.media_file_mut().expect("media preset").audio =
            AudioCodecConfig::Mp3 { bitrate_kbps: 192 };
        let error = resolve_export_delivery(&preset, &settings, &environment)
            .expect_err("MP3 must not accept 7.1 by channel count");
        assert_eq!(error.code, ExportDeliveryIssueCode::UnsupportedAudioLayout);

        settings.audio_channel_layout = AudioChannelLayout::speakers([
            mondrian_core::AudioChannelPosition::FrontLeft,
            mondrian_core::AudioChannelPosition::FrontRight,
            mondrian_core::AudioChannelPosition::TopCenter,
        ])
        .expect("custom speaker layout");
        preset.media_file_mut().expect("media preset").audio =
            AudioCodecConfig::Aac { bitrate_kbps: 192 };
        let error = resolve_export_delivery(&preset, &settings, &environment)
            .expect_err("custom order needs an explicit encoding Adapter");
        assert_eq!(error.code, ExportDeliveryIssueCode::UnsupportedAudioLayout);
        assert!(error.detail.contains(&settings.audio_channel_layout.to_string()));
    }

    #[test]
    fn matroska_pcm_is_rejected_before_execution_without_guessing_speaker_identity() {
        let environment = ProjectColorEnvironment::default();
        for layout in [
            AudioChannelLayout::Mono,
            AudioChannelLayout::Stereo,
            AudioChannelLayout::Front30,
            AudioChannelLayout::Front31,
            AudioChannelLayout::Surround51Side,
            AudioChannelLayout::Surround51Back,
            AudioChannelLayout::Surround71,
        ] {
            let settings = SequenceSettings { audio_channel_layout: layout, ..Default::default() };
            for bit_depth in [16, 24, 32] {
                let mut preset = ExportPreset::h264_aac_sdr_1080p();
                let media = preset.media_file_mut().expect("media preset");
                media.container = Container::Mkv;
                media.audio = AudioCodecConfig::Pcm { bit_depth };
                let error = resolve_export_delivery(&preset, &settings, &environment)
                    .expect_err("channel count alone cannot prove PCM speaker identity");
                assert_eq!(
                    error.code,
                    ExportDeliveryIssueCode::UnsupportedContainerAudio
                );
                assert!(error.detail.contains("channel-layout identity"));

                preset.media_file_mut().unwrap().container = Container::Mov;
                resolve_export_delivery(&preset, &settings, &environment)
                    .expect("MOV has an explicit PCM channel-layout lowering");
            }
        }
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        preset.media_file_mut().unwrap().container = Container::Mkv;
        resolve_export_delivery(&preset, &SequenceSettings::default(), &environment)
            .expect("Matroska AAC remains admitted");
    }

    #[test]
    fn explicit_log_target_does_not_mutate_sequence_program_output() {
        let settings = SequenceSettings::default();
        let sequence_output = settings.color.program_output.clone();
        let mut preset = ExportPreset::prores_4444_alpha();
        preset.alpha_mode = ExportAlphaMode::FlattenBlack;
        preset.color_target = ExportColorTarget::Colorimetric(ColorSpace::AppleLogBt2020);

        let contract =
            resolve_export_delivery(&preset, &settings, &ProjectColorEnvironment::default())
                .expect("explicit 12-bit ProRes log output should be admitted");

        assert_eq!(settings.color.program_output, sequence_output);
        assert_eq!(
            contract.color_target.color_space,
            ColorSpace::AppleLogBt2020
        );
        assert!(!contract.color_target.tone_map);
        assert_eq!(
            contract.color_target.output_transform,
            OutputTransformIntent::Colorimetric
        );
    }

    #[test]
    fn subsampled_dimensions_fail_instead_of_being_normalized() {
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        preset.resolution = Some(Resolution { width: 1_919, height: 1_080 });

        let error = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect_err("odd 4:2:0 width must fail closed");
        assert_eq!(error.code, ExportDeliveryIssueCode::InvalidResolution);
        assert!(error.detail.contains("不会静默裁切"));
    }

    #[test]
    fn rate_control_requires_a_complete_vbv_pair() {
        let mut preset = ExportPreset::h264_aac_sdr_1080p();
        preset.media_file_mut().expect("media preset").video = VideoCodecConfig::H264 {
            profile: H264Profile::High,
            rate_control: VideoRateControl {
                crf: 18,
                max_bitrate_kbps: Some(8_000),
                buffer_size_kbits: None,
            },
        };

        let error = resolve_export_delivery(
            &preset,
            &SequenceSettings::default(),
            &ProjectColorEnvironment::default(),
        )
        .expect_err("partial VBV state must be rejected");
        assert_eq!(error.code, ExportDeliveryIssueCode::InvalidRateControl);
    }
}
