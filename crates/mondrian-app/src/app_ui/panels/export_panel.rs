use super::*;

fn export_preset_update_action(preset: ExportPreset) -> Action {
    export_edit_draft_action(ExportDraftEdit::Preset(preset))
}

fn export_container_label(container: &Container) -> &'static str {
    match container {
        Container::Mp4 => "MP4",
        Container::Mov => "MOV",
        Container::Mkv => "Matroska (MKV)",
        Container::Gif => "GIF",
        Container::Mxf => "MXF",
        Container::Webm => "WebM",
    }
}

fn export_container_items(preset: &ExportPreset) -> Vec<MenuItem> {
    if preset.media_file().is_none() {
        return Vec::new();
    }
    [
        Container::Mp4,
        Container::Mov,
        Container::Mkv,
        Container::Mxf,
        Container::Webm,
        Container::Gif,
    ]
    .into_iter()
    .map(|container| {
        let label = export_container_label(&container);
        let mut updated = preset.clone();
        if let Some(media) = updated.media_file_mut() {
            media.container = container;
        }
        MenuItem::new(label, export_preset_update_action(updated))
    })
    .collect()
}

fn export_video_codec_label(video: &VideoCodecConfig) -> &'static str {
    if let Some(label) = mondrian_export::mezzanine::professional_mezzanine_label(video) {
        return label;
    }
    match video {
        VideoCodecConfig::H264 { profile: H264Profile::High, .. } => "H.264 High",
        VideoCodecConfig::Hevc { profile: HevcProfile::Main, .. } => "HEVC Main",
        VideoCodecConfig::Hevc { profile: HevcProfile::Main10, .. } => "HEVC Main 10",
        VideoCodecConfig::Av1 { profile: Av1Profile::Main, .. } => "AV1 Main",
        VideoCodecConfig::ProRes { profile: ProResProfile::Proxy } => "ProRes 422 Proxy",
        VideoCodecConfig::ProRes { profile: ProResProfile::Lt } => "ProRes 422 LT",
        VideoCodecConfig::ProRes { profile: ProResProfile::Standard } => "ProRes 422",
        VideoCodecConfig::ProRes { profile: ProResProfile::Hq } => "ProRes 422 HQ",
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFour } => "ProRes 4444",
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFourXq } => "ProRes 4444 XQ",
        VideoCodecConfig::Gif { .. } => "GIF palette",
        VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. } => unreachable!("handled above"),
    }
}

fn export_image_sequence_format_label(
    format: ImageSequenceFormat,
    localizer: &Localizer,
) -> String {
    let message_id = match format {
        ImageSequenceFormat::Png8 => "export-image-png8",
        ImageSequenceFormat::Png16 => "export-image-png16",
        ImageSequenceFormat::OpenExrHalf => "export-image-exr-half",
        ImageSequenceFormat::OpenExrFloat => "export-image-exr-float",
        ImageSequenceFormat::Dpx16 => "export-image-dpx16",
        ImageSequenceFormat::Tiff16 => "export-image-tiff16",
        ImageSequenceFormat::TiffFloat => "export-image-tiff-float",
    };
    localizer.text(message_id)
}

fn export_video_rate_control(video: &VideoCodecConfig) -> Option<(VideoRateControl, u8)> {
    match video {
        VideoCodecConfig::H264 { rate_control, .. }
        | VideoCodecConfig::Hevc { rate_control, .. } => Some((*rate_control, 51)),
        VideoCodecConfig::Av1 { rate_control, .. } => Some((*rate_control, 63)),
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => None,
    }
}

pub(super) fn export_video_codec_items(preset: &ExportPreset) -> Vec<MenuItem> {
    let Some(media) = preset.media_file() else {
        return Vec::new();
    };
    let rate_control = export_video_rate_control(&media.video)
        .map(|(rate_control, _)| rate_control)
        .unwrap_or_else(|| VideoRateControl::constant_quality(20));
    let (gif_colors, gif_dither) = match media.video {
        VideoCodecConfig::Gif { colors, dither } => (colors, dither),
        _ => (256, true),
    };
    let choices = vec![
        VideoCodecConfig::H264 { profile: H264Profile::High, rate_control },
        VideoCodecConfig::Hevc { profile: HevcProfile::Main, rate_control },
        VideoCodecConfig::Hevc { profile: HevcProfile::Main10, rate_control },
        VideoCodecConfig::Av1 { profile: Av1Profile::Main, rate_control },
        VideoCodecConfig::ProRes { profile: ProResProfile::Proxy },
        VideoCodecConfig::ProRes { profile: ProResProfile::Lt },
        VideoCodecConfig::ProRes { profile: ProResProfile::Standard },
        VideoCodecConfig::ProRes { profile: ProResProfile::Hq },
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFour },
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFourXq },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Lb },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Sq },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Hq },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::Hqx },
        VideoCodecConfig::DnxHr { profile: DnxHrProfile::FourFourFour },
        VideoCodecConfig::AvcIntra { class: AvcIntraClass::Class100 },
        VideoCodecConfig::AvcIntra { class: AvcIntraClass::Class200 },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::Yuv422Eight },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::Yuv422Ten },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::RgbEight },
        VideoCodecConfig::Uncompressed { format: UncompressedVideoFormat::RgbTen },
        VideoCodecConfig::Gif { colors: gif_colors, dither: gif_dither },
    ];
    choices
        .into_iter()
        .map(|video| {
            let label = export_video_codec_label(&video);
            let mut updated = preset.clone();
            let video_coding = match video {
                VideoCodecConfig::H264 { .. } | VideoCodecConfig::Hevc { .. } => {
                    VideoCodingStructure::h26x_delivery()
                }
                VideoCodecConfig::Av1 { .. } => VideoCodingStructure::av1_delivery(),
                VideoCodecConfig::ProRes { .. }
                | VideoCodecConfig::DnxHr { .. }
                | VideoCodecConfig::AvcIntra { .. }
                | VideoCodecConfig::Uncompressed { .. }
                | VideoCodecConfig::Gif { .. } => VideoCodingStructure::IntraOnly,
            };
            if let Some(defaults) =
                mondrian_export::mezzanine::professional_mezzanine_authoring_defaults(&video)
            {
                updated.video_signal.bit_depth = ExportParameter::Explicit(defaults.bit_depth);
                updated.video_signal.range = ExportParameter::Explicit(defaults.video_range);
                updated.video_signal.chroma_sampling = defaults.chroma_sampling;
                updated.alpha_mode = ExportAlphaMode::FlattenBlack;
                if let Some(resolution) = defaults.resolution {
                    updated.resolution = Some(ExportResolution {
                        width: resolution.width,
                        height: resolution.height,
                    });
                }
                if let Some(frame_rate) = defaults.frame_rate {
                    updated.frame_rate = ExportParameter::Explicit(frame_rate);
                }
            }
            if let Some(media) = updated.media_file_mut() {
                media.video_coding = video_coding;
                media.video = video.clone();
                if let Some(defaults) =
                    mondrian_export::mezzanine::professional_mezzanine_authoring_defaults(&video)
                {
                    media.container = defaults.container;
                    if defaults.video_only {
                        media.audio = AudioCodecConfig::Disabled;
                    }
                }
            }
            MenuItem::new(label, export_preset_update_action(updated))
        })
        .collect()
}

fn export_audio_codec_label(audio: &AudioCodecConfig, localizer: &Localizer) -> String {
    match audio {
        AudioCodecConfig::Disabled => localizer.text("export-no-audio"),
        AudioCodecConfig::Aac { .. } => "AAC".to_owned(),
        AudioCodecConfig::Pcm { .. } => "PCM".to_owned(),
        AudioCodecConfig::Mp3 { .. } => "MP3".to_owned(),
    }
}

fn export_audio_codec_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    let Some(media) = preset.media_file() else {
        return Vec::new();
    };
    let aac_bitrate = match media.audio {
        AudioCodecConfig::Aac { bitrate_kbps } => bitrate_kbps,
        _ => 192,
    };
    let pcm_bit_depth = match media.audio {
        AudioCodecConfig::Pcm { bit_depth } => bit_depth,
        _ => 24,
    };
    let mp3_bitrate = match media.audio {
        AudioCodecConfig::Mp3 { bitrate_kbps } => bitrate_kbps,
        _ => 192,
    };
    [
        AudioCodecConfig::Disabled,
        AudioCodecConfig::Aac { bitrate_kbps: aac_bitrate },
        AudioCodecConfig::Pcm { bit_depth: pcm_bit_depth },
        AudioCodecConfig::Mp3 { bitrate_kbps: mp3_bitrate },
    ]
    .into_iter()
    .map(|audio| {
        let label = export_audio_codec_label(&audio, localizer);
        let mut updated = preset.clone();
        if let Some(media) = updated.media_file_mut() {
            media.audio = audio;
        }
        MenuItem::new(label, export_preset_update_action(updated))
    })
    .collect()
}

fn export_resolution_label(resolution: Option<ExportResolution>, localizer: &Localizer) -> String {
    resolution
        .map(|resolution| format!("{} × {}", resolution.width, resolution.height))
        .unwrap_or_else(|| localizer.text("export-follow-sequence"))
}

fn export_resolution_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        (localizer.text("export-follow-sequence"), None),
        (
            "1280 × 720".to_owned(),
            Some(ExportResolution { width: 1280, height: 720 }),
        ),
        (
            "1920 × 1080".to_owned(),
            Some(ExportResolution { width: 1920, height: 1080 }),
        ),
        (
            "UHD 3840 × 2160".to_owned(),
            Some(ExportResolution { width: 3840, height: 2160 }),
        ),
        (
            "DCI 4096 × 2160".to_owned(),
            Some(ExportResolution { width: 4096, height: 2160 }),
        ),
    ]
    .into_iter()
    .map(|(label, resolution)| {
        let mut updated = preset.clone();
        updated.resolution = resolution;
        MenuItem::new(label, export_preset_update_action(updated))
    })
    .collect()
}

fn export_frame_rate_label(frame_rate: ExportParameter<Rational>, localizer: &Localizer) -> String {
    match frame_rate {
        ExportParameter::FollowSequence => localizer.text("export-follow-sequence"),
        ExportParameter::Explicit(frame_rate) => frame_rate_label(frame_rate),
    }
}

fn export_frame_rate_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    std::iter::once(ExportParameter::FollowSequence)
        .chain(Rational::SEQUENCE_FRAME_RATES.into_iter().map(ExportParameter::Explicit))
        .map(|frame_rate| {
            let mut updated = preset.clone();
            updated.frame_rate = frame_rate;
            MenuItem::new(
                export_frame_rate_label(frame_rate, localizer),
                export_preset_update_action(updated),
            )
        })
        .collect()
}

fn export_bit_depth_label(
    bit_depth: ExportParameter<DeliveryBitDepth>,
    localizer: &Localizer,
) -> String {
    match bit_depth {
        ExportParameter::FollowSequence => localizer.text("export-follow-sequence"),
        ExportParameter::Explicit(DeliveryBitDepth::Eight) => {
            localizer.format_text("export-depth-value", "bits", "8")
        }
        ExportParameter::Explicit(DeliveryBitDepth::Ten) => {
            localizer.format_text("export-depth-value", "bits", "10")
        }
        ExportParameter::Explicit(DeliveryBitDepth::Twelve) => {
            localizer.format_text("export-depth-value", "bits", "12")
        }
    }
}

fn export_bit_depth_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        ExportParameter::FollowSequence,
        ExportParameter::Explicit(DeliveryBitDepth::Eight),
        ExportParameter::Explicit(DeliveryBitDepth::Ten),
        ExportParameter::Explicit(DeliveryBitDepth::Twelve),
    ]
    .into_iter()
    .map(|bit_depth| {
        let mut updated = preset.clone();
        updated.video_signal.bit_depth = bit_depth;
        MenuItem::new(
            export_bit_depth_label(bit_depth, localizer),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_video_range_label(range: ExportParameter<VideoRange>, localizer: &Localizer) -> String {
    match range {
        ExportParameter::FollowSequence => localizer.text("export-follow-sequence"),
        ExportParameter::Explicit(VideoRange::Full) => localizer.text("export-video-range-full"),
        ExportParameter::Explicit(VideoRange::Legal) => localizer.text("export-video-range-legal"),
    }
}

fn export_video_range_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        ExportParameter::FollowSequence,
        ExportParameter::Explicit(VideoRange::Full),
        ExportParameter::Explicit(VideoRange::Legal),
    ]
    .into_iter()
    .map(|range| {
        let mut updated = preset.clone();
        updated.video_signal.range = range;
        MenuItem::new(
            export_video_range_label(range, localizer),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_chroma_label(chroma: ExportChromaSampling) -> &'static str {
    match chroma {
        ExportChromaSampling::Yuv420 => "YUV 4:2:0",
        ExportChromaSampling::Yuv422 => "YUV 4:2:2",
        ExportChromaSampling::Yuv444 => "YUV 4:4:4",
        ExportChromaSampling::Rgb => "RGB",
    }
}

fn export_chroma_items(preset: &ExportPreset) -> Vec<MenuItem> {
    [
        ExportChromaSampling::Yuv420,
        ExportChromaSampling::Yuv422,
        ExportChromaSampling::Yuv444,
        ExportChromaSampling::Rgb,
    ]
    .into_iter()
    .map(|chroma| {
        let mut updated = preset.clone();
        updated.video_signal.chroma_sampling = chroma;
        MenuItem::new(
            export_chroma_label(chroma),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_alpha_mode_label(alpha_mode: ExportAlphaMode, localizer: &Localizer) -> String {
    localizer.text(match alpha_mode {
        ExportAlphaMode::FlattenBlack => "export-alpha-flatten-black",
        ExportAlphaMode::Preserve => "export-alpha-preserve",
    })
}

fn export_alpha_mode_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [ExportAlphaMode::FlattenBlack, ExportAlphaMode::Preserve]
        .into_iter()
        .map(|alpha_mode| {
            let mut updated = preset.clone();
            updated.alpha_mode = alpha_mode;
            MenuItem::new(
                export_alpha_mode_label(alpha_mode, localizer),
                export_preset_update_action(updated),
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExportColorTargetMode {
    FollowSequence,
    RenderingView,
    Colorimetric,
}

fn export_color_target_mode(target: ExportColorTarget) -> ExportColorTargetMode {
    match target {
        ExportColorTarget::FollowSequence => ExportColorTargetMode::FollowSequence,
        ExportColorTarget::RenderingView(_) => ExportColorTargetMode::RenderingView,
        ExportColorTarget::Colorimetric(_) => ExportColorTargetMode::Colorimetric,
    }
}

fn export_color_target_mode_label(mode: ExportColorTargetMode, localizer: &Localizer) -> String {
    localizer.text(match mode {
        ExportColorTargetMode::FollowSequence => "export-color-follow-sequence",
        ExportColorTargetMode::RenderingView => "export-color-rendering-view",
        ExportColorTargetMode::Colorimetric => "export-color-colorimetric",
    })
}

fn export_color_target_label(target: ExportColorTarget, localizer: &Localizer) -> String {
    match target {
        ExportColorTarget::FollowSequence => {
            export_color_target_mode_label(ExportColorTargetMode::FollowSequence, localizer)
        }
        ExportColorTarget::RenderingView(color_space) => format!(
            "{} / {}",
            export_color_target_mode_label(ExportColorTargetMode::RenderingView, localizer),
            color_space_label(color_space)
        ),
        ExportColorTarget::Colorimetric(color_space) => format!(
            "{} / {}",
            export_color_target_mode_label(ExportColorTargetMode::Colorimetric, localizer),
            color_space_label(color_space)
        ),
    }
}

pub(super) fn export_color_target_with_mode(
    target: ExportColorTarget,
    mode: ExportColorTargetMode,
) -> ExportColorTarget {
    match mode {
        ExportColorTargetMode::FollowSequence => ExportColorTarget::FollowSequence,
        ExportColorTargetMode::RenderingView => {
            let color_space = match target {
                ExportColorTarget::RenderingView(color_space)
                | ExportColorTarget::Colorimetric(color_space)
                    if color_space.is_display_referred() =>
                {
                    color_space
                }
                ExportColorTarget::FollowSequence
                | ExportColorTarget::RenderingView(_)
                | ExportColorTarget::Colorimetric(_) => ColorSpace::Rec709,
            };
            ExportColorTarget::RenderingView(color_space)
        }
        ExportColorTargetMode::Colorimetric => {
            let color_space = match target {
                ExportColorTarget::RenderingView(color_space)
                | ExportColorTarget::Colorimetric(color_space)
                    if is_explicit_export_color_space(color_space) =>
                {
                    color_space
                }
                ExportColorTarget::FollowSequence
                | ExportColorTarget::RenderingView(_)
                | ExportColorTarget::Colorimetric(_) => ColorSpace::Rec709,
            };
            ExportColorTarget::Colorimetric(color_space)
        }
    }
}

fn is_explicit_export_color_space(color_space: ColorSpace) -> bool {
    color_space.is_display_referred() || color_space.encoding().is_scene_log()
}

pub(super) fn export_color_target_spaces(
    mode: ExportColorTargetMode,
    preset: &ExportPreset,
) -> Vec<ColorSpace> {
    ColorSpace::ALL
        .into_iter()
        .filter(|color_space| match mode {
            ExportColorTargetMode::FollowSequence => false,
            ExportColorTargetMode::RenderingView => color_space.is_display_referred(),
            ExportColorTargetMode::Colorimetric => {
                is_explicit_export_color_space(*color_space)
                    || (preset.image_sequence_format().is_some_and(|format| {
                        !matches!(
                            format,
                            ImageSequenceFormat::Png8 | ImageSequenceFormat::Png16
                        )
                    }) && color_space.is_scene_linear())
            }
        })
        .collect()
}

fn export_color_target_mode_items(preset: &ExportPreset, localizer: &Localizer) -> Vec<MenuItem> {
    [
        ExportColorTargetMode::FollowSequence,
        ExportColorTargetMode::RenderingView,
        ExportColorTargetMode::Colorimetric,
    ]
    .into_iter()
    .map(|mode| {
        let mut updated = preset.clone();
        updated.color_target = export_color_target_with_mode(updated.color_target, mode);
        MenuItem::new(
            export_color_target_mode_label(mode, localizer),
            export_preset_update_action(updated),
        )
    })
    .collect()
}

fn export_color_target_space_items(preset: &ExportPreset) -> Vec<MenuItem> {
    let mode = export_color_target_mode(preset.color_target);
    export_color_target_spaces(mode, preset)
        .into_iter()
        .map(|color_space| {
            let mut updated = preset.clone();
            updated.color_target = match mode {
                ExportColorTargetMode::FollowSequence => ExportColorTarget::FollowSequence,
                ExportColorTargetMode::RenderingView => {
                    ExportColorTarget::RenderingView(color_space)
                }
                ExportColorTargetMode::Colorimetric => ExportColorTarget::Colorimetric(color_space),
            };
            MenuItem::new(
                color_space_label(color_space),
                export_preset_update_action(updated),
            )
        })
        .collect()
}

fn export_with_rate_control(
    mut preset: ExportPreset,
    rate_control: VideoRateControl,
) -> ExportPreset {
    let Some(media) = preset.media_file_mut() else {
        return preset;
    };
    match &mut media.video {
        VideoCodecConfig::H264 { rate_control: current, .. }
        | VideoCodecConfig::Hevc { rate_control: current, .. }
        | VideoCodecConfig::Av1 { rate_control: current, .. } => *current = rate_control,
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => {}
    }
    preset
}

#[derive(Clone, Copy)]
pub(super) enum ProfessionalMetadataField {
    Title,
    Issuer,
    Creator,
    Language,
}

pub(super) fn export_professional_metadata_action(
    mut preset: ExportPreset,
    field: ProfessionalMetadataField,
    value: &str,
) -> Action {
    if let ExportArtifactEncoding::ProfessionalDelivery(delivery) = &mut preset.artifact {
        match field {
            ProfessionalMetadataField::Title => delivery.metadata.title = value.to_owned(),
            ProfessionalMetadataField::Issuer => delivery.metadata.issuer = value.to_owned(),
            ProfessionalMetadataField::Creator => delivery.metadata.creator = value.to_owned(),
            ProfessionalMetadataField::Language => delivery.metadata.language = value.to_owned(),
        }
    }
    export_preset_update_action(preset)
}

pub(super) fn export_panel(model: &ExportPanelModel, localizer: &Localizer) -> PropertyPanel {
    let mut preset_label = model
        .presets
        .get(model.selected_preset_idx)
        .or_else(|| model.presets.first())
        .map(|option| option.label.clone())
        .unwrap_or_else(|| localizer.text("export-status-no-presets"));
    if model.preset_customized {
        preset_label.push_str(&localizer.text("export-preset-modified"));
    }
    let preset_items = model
        .presets
        .iter()
        .map(|option| {
            MenuItem::new(
                option.label.clone(),
                export_edit_draft_action(ExportDraftEdit::BuiltinPreset(option.id)),
            )
        })
        .collect::<Vec<_>>();
    let preset_dropdown = Dropdown::new(preset_label, preset_items).with_max_visible_items(6);
    let media = model.preset.media_file();
    let professional = model.preset.professional_delivery();
    let professional_container_label = professional.map(|delivery| match delivery.profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => {
            localizer.text("export-container-imf")
        }
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => "AS-11 X9 OP1a MXF".to_owned(),
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => localizer.text("export-container-dcp"),
    });
    let professional_video_label = professional.map(|delivery| match delivery.profile {
        ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => {
            "ProRes 422 HQ / RDD 45".to_owned()
        }
        ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => "AVC High 4:2:2 / AS-11 X9".to_owned(),
        ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => {
            localizer.text("export-professional-dcp-video")
        }
    });
    let container_dropdown = Dropdown::new(
        media
            .map(|media| export_container_label(&media.container).to_owned())
            .or(professional_container_label)
            .unwrap_or_else(|| localizer.text("export-image-sequence-directory")),
        export_container_items(&model.preset),
    )
    .with_max_visible_items(6)
    .enabled(media.is_some() && professional.is_none());
    let video_codec_dropdown = Dropdown::new(
        media
            .map(|media| export_video_codec_label(&media.video).to_owned())
            .or(professional_video_label)
            .unwrap_or_else(|| {
                model
                    .preset
                    .image_sequence_format()
                    .map(|format| export_image_sequence_format_label(format, localizer))
                    .unwrap_or_else(|| localizer.text("export-no-video"))
            }),
        export_video_codec_items(&model.preset),
    )
    .with_max_visible_items(8)
    .enabled(media.is_some() && professional.is_none());
    let resolution_dropdown = Dropdown::new(
        export_resolution_label(model.preset.resolution, localizer),
        export_resolution_items(&model.preset, localizer),
    )
    .with_max_visible_items(5)
    .enabled(professional.is_none());
    let frame_rate_dropdown = Dropdown::new(
        export_frame_rate_label(model.preset.frame_rate, localizer),
        export_frame_rate_items(&model.preset, localizer),
    )
    .with_max_visible_items(8)
    .enabled(professional.is_none());
    let bit_depth_dropdown = Dropdown::new(
        export_bit_depth_label(model.preset.video_signal.bit_depth, localizer),
        export_bit_depth_items(&model.preset, localizer),
    )
    .with_max_visible_items(4)
    .enabled(media.is_some() && professional.is_none());
    let color_target_mode = export_color_target_mode(model.preset.color_target);
    let color_target_mode_dropdown = Dropdown::new(
        export_color_target_mode_label(color_target_mode, localizer),
        export_color_target_mode_items(&model.preset, localizer),
    )
    .with_max_visible_items(3)
    .enabled(professional.is_none());
    let color_target_space_label = match model.preset.color_target {
        ExportColorTarget::FollowSequence => localizer.text("export-follow-sequence-output"),
        ExportColorTarget::RenderingView(color_space)
        | ExportColorTarget::Colorimetric(color_space) => color_space_label(color_space).to_owned(),
    };
    let color_target_space_dropdown = Dropdown::new(
        color_target_space_label,
        export_color_target_space_items(&model.preset),
    )
    .with_max_visible_items(8)
    .enabled(professional.is_none() && color_target_mode != ExportColorTargetMode::FollowSequence);
    let video_range_dropdown = Dropdown::new(
        export_video_range_label(model.preset.video_signal.range, localizer),
        export_video_range_items(&model.preset, localizer),
    )
    .with_max_visible_items(3)
    .enabled(media.is_some() && professional.is_none());
    let chroma_dropdown = Dropdown::new(
        export_chroma_label(model.preset.video_signal.chroma_sampling),
        export_chroma_items(&model.preset),
    )
    .with_max_visible_items(4)
    .enabled(media.is_some() && professional.is_none());
    let alpha_dropdown = Dropdown::new(
        export_alpha_mode_label(model.preset.alpha_mode, localizer),
        export_alpha_mode_items(&model.preset, localizer),
    )
    .with_max_visible_items(2)
    .enabled(professional.is_none());
    let legalizer_preset = model.preset.clone();
    let legalizer_checkbox = Checkbox::new(
        localizer.text("export-legal-rgb-range"),
        model.preset.legalizer == SignalLegalizer::ClampRgb,
    )
    .enabled(
        professional.is_none()
            && !matches!(
                model.preset.artifact,
                mondrian_export::preset::ExportArtifactEncoding::AudioStems { .. }
            ),
    )
    .on_change(move |enabled| {
        let mut updated = legalizer_preset.clone();
        updated.legalizer = if enabled {
            SignalLegalizer::ClampRgb
        } else {
            SignalLegalizer::Off
        };
        export_preset_update_action(updated)
    });
    let metadata = professional.map(|delivery| delivery.metadata.clone());
    let metadata_enabled = metadata.is_some();
    let title_preset = model.preset.clone();
    let title_input = TextInput::new(localizer.text("export-delivery-title"))
        .with_text(metadata.as_ref().map(|value| value.title.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                title_preset.clone(),
                ProfessionalMetadataField::Title,
                value,
            )
        });
    let issuer_preset = model.preset.clone();
    let issuer_input = TextInput::new(localizer.text("export-issuer"))
        .with_text(metadata.as_ref().map(|value| value.issuer.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                issuer_preset.clone(),
                ProfessionalMetadataField::Issuer,
                value,
            )
        });
    let creator_preset = model.preset.clone();
    let creator_input = TextInput::new(localizer.text("export-creator-system"))
        .with_text(metadata.as_ref().map(|value| value.creator.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                creator_preset.clone(),
                ProfessionalMetadataField::Creator,
                value,
            )
        });
    let language_preset = model.preset.clone();
    let language_input = TextInput::new(localizer.text("export-language"))
        .with_text(metadata.as_ref().map(|value| value.language.clone()).unwrap_or_default())
        .enabled(metadata_enabled)
        .on_change(move |value| {
            export_professional_metadata_action(
                language_preset.clone(),
                ProfessionalMetadataField::Language,
                value,
            )
        });

    let selected_sequence = model.selected_sequence();
    let sequence_label = selected_sequence
        .map(|sequence| sequence.name.clone())
        .unwrap_or_else(|| localizer.text("export-no-sequence"));
    let sequence_items = model
        .sequences
        .iter()
        .map(|sequence| {
            MenuItem::new(
                sequence.name.clone(),
                export_edit_draft_action(ExportDraftEdit::Sequence(Some(sequence.id))),
            )
        })
        .collect::<Vec<_>>();
    let sequence_dropdown =
        Dropdown::new(sequence_label, sequence_items).enabled(!model.sequences.is_empty());

    let range_dropdown = Dropdown::new(
        export_range_label(model.range, localizer),
        vec![
            MenuItem::new(
                export_range_label(TimelineExportRange::SequenceInOut, localizer),
                export_edit_draft_action(ExportDraftEdit::Range(
                    TimelineExportRange::SequenceInOut,
                )),
            ),
            MenuItem::new(
                export_range_label(TimelineExportRange::EntireSequence, localizer),
                export_edit_draft_action(ExportDraftEdit::Range(
                    TimelineExportRange::EntireSequence,
                )),
            ),
        ],
    )
    .enabled(model.can_select_range());
    let dynamic_hdr_dropdown = Dropdown::new(
        model.dynamic_hdr.intent_label.clone(),
        model
            .dynamic_hdr
            .intent_actions
            .iter()
            .map(|item| MenuItem::new(item.label.clone(), item.action.clone()))
            .collect(),
    )
    .with_max_visible_items(8)
    .enabled(!model.dynamic_hdr.intent_actions.is_empty());

    let selected_preset = model.selected_preset();
    let output_extension = selected_preset.map(export_preset_extension).unwrap_or("mp4").to_owned();
    let can_choose_output = model.can_choose_output();
    let output_browse = AppIcon::Folder
        .text_button_or_label(localizer.text("export-browse"))
        .on_click(app_shell_export_output_dialog_action(
            ExportOutputDialogPayload {
                default_file_name: export_default_file_name(selected_preset),
                extension: output_extension,
                retry_job_id: None,
            },
        ))
        .enabled(can_choose_output);
    let output_input = TextInput::new(localizer.text("export-output-path"))
        .with_text(model.output_path.clone())
        .enabled(can_choose_output)
        .on_commit(|text| export_edit_draft_action(ExportDraftEdit::OutputPath(text.to_owned())));
    let output_row = FlexContainer::row(vec![
        FlexChild::flex(Box::new(output_input), 1.0),
        FlexChild::fixed(Box::new(output_browse)),
    ])
    .with_gap(8.0);
    let replace_checkbox = Checkbox::new(
        localizer.text("export-replace-existing-once"),
        model.output_policy == mondrian_export::preset::ExportOutputPolicy::OverwriteExisting,
    )
    .enabled(model.can_replace_output && can_choose_output)
    .on_change(|enabled| {
        export_edit_draft_action(ExportDraftEdit::OutputPolicy(if enabled {
            mondrian_export::preset::ExportOutputPolicy::OverwriteExisting
        } else {
            mondrian_export::preset::ExportOutputPolicy::CreateNew
        }))
    });
    let enqueue_action = crate::app::ui_actions::export_enqueue_draft_action();
    let enqueue_button = AppIcon::Export
        .text_button_or_label(localizer.text("export-add-to-queue"))
        .primary()
        .enabled(model.can_enqueue())
        .on_click(enqueue_action);
    let ancillary_import = AppIcon::Folder
        .text_button_or_label(localizer.text("export-import-anc"))
        .on_click(crate::app::ui_actions::app_shell_import_export_ancillary_dialog_action());
    let ancillary_clear = AppIcon::Trash
        .text_button_or_label(localizer.text("export-remove"))
        .enabled(model.ancillary.is_some())
        .on_click(export_edit_draft_action(ExportDraftEdit::ClearAncillary));
    let ancillary_row = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(ancillary_import)),
        FlexChild::fixed(Box::new(ancillary_clear)),
    ])
    .with_gap(current_theme().spacing.sm);
    let ancillary_source = model
        .ancillary
        .as_ref()
        .map(|item| item.path.display().to_string())
        .unwrap_or_else(|| localizer.text("export-anc-none"));
    let ancillary_range = model
        .ancillary
        .as_ref()
        .map(|item| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("last", item.program.frame_count().saturating_sub(1) as i64);
            args.set("count", item.program.frame_count() as i64);
            args.set("start", item.program.source_start().to_string());
            localizer.format("export-anc-frame-range", Some(&args))
        })
        .unwrap_or_else(|| "—".to_owned());
    let ancillary_cadence = model
        .ancillary
        .as_ref()
        .map(|item| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set(
                "rate",
                format!(
                    "{}/{}",
                    item.program.output_frame_rate().num,
                    item.program.output_frame_rate().den
                ),
            );
            args.set("packets", item.packet_count as i64);
            localizer.format("export-anc-cadence", Some(&args))
        })
        .unwrap_or_else(|| "—".to_owned());
    let ancillary_readiness = model.ancillary_error.clone().unwrap_or_else(|| {
        if let Some(source) =
            model.ancillary.as_ref().and_then(|item| item.program.caption_source())
        {
            let format = match source.source_format {
                mondrian_broadcast::CaptionSourceFormat::ScenaristSccV1 => {
                    localizer.text("export-anc-source-scc")
                }
                mondrian_broadcast::CaptionSourceFormat::RawCdpSt334_2_2015 => {
                    localizer.text("export-anc-source-cdp")
                }
            };
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("format", format);
            args.set("version", source.importer_version as i64);
            args.set("channels", format!("{:04b}", source.cea608_channels));
            args.set("services", format!("{:?}", source.cea708_services));
            localizer.format("export-anc-caption-readiness", Some(&args))
        } else if model.ancillary.is_some() {
            localizer.text("export-anc-structure-readiness")
        } else {
            localizer.text("export-anc-guidance")
        }
    });
    let pse_import = AppIcon::Folder
        .text_button_or_label(localizer.text("export-import-pse"))
        .on_click(crate::app::ui_actions::app_shell_import_export_pse_dialog_action());
    let pse_clear = AppIcon::Trash
        .text_button_or_label(localizer.text("export-remove"))
        .enabled(model.regulatory_pse.is_some())
        .on_click(export_edit_draft_action(
            ExportDraftEdit::ClearRegulatoryPse,
        ));
    let pse_row = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(pse_import)),
        FlexChild::fixed(Box::new(pse_clear)),
    ])
    .with_gap(current_theme().spacing.sm);
    let pse_identity = model
        .regulatory_pse
        .as_ref()
        .map(|item| {
            format!(
                "{} / {}",
                item.provider.approval.provider_id, item.provider.approval.provider_version
            )
        })
        .unwrap_or_else(|| localizer.text("export-pse-none"));
    let pse_status = if model.regulatory_pse.is_some() {
        localizer.text("export-pse-configured")
    } else {
        localizer.text("export-pse-guidance")
    };
    let clear_terminal_button = AppIcon::Trash
        .text_button_or_label(localizer.text("export-clear-finished"))
        .enabled(model.can_clear_terminal_history)
        .on_click(export_clear_terminal_history_action());

    let sequence_summary = selected_sequence
        .map(|sequence| {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("video", sequence.video_clips as i64);
            args.set("audio", sequence.audio_clips as i64);
            localizer.format("export-sequence-summary", Some(&args))
        })
        .unwrap_or_else(|| localizer.text("export-no-exportable-sequence"));
    let status_text = model.readiness_status();

    let mut format_section = PropertySection::new(localizer.text("export-format"))
        .with_row(PropertyRow::new(
            localizer.text("export-container"),
            Box::new(container_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-video-codec"),
            Box::new(video_codec_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-resolution"),
            Box::new(resolution_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-frame-rate"),
            Box::new(frame_rate_dropdown),
        ));
    if let Some(resolution) = model.preset.resolution {
        let width_preset = model.preset.clone();
        let width_input = NumberInput::new(
            resolution.width as i64,
            mondrian_timeline::SequenceSettings::MIN_WIDTH as i64,
            mondrian_timeline::SequenceSettings::MAX_WIDTH as i64,
        )
        .with_step(1)
        .on_change(move |width| {
            let mut updated = width_preset.clone();
            if let Some(resolution) = &mut updated.resolution {
                resolution.width = width as u32;
            }
            export_preset_update_action(updated)
        });
        let height_preset = model.preset.clone();
        let height_input = NumberInput::new(
            resolution.height as i64,
            mondrian_timeline::SequenceSettings::MIN_HEIGHT as i64,
            mondrian_timeline::SequenceSettings::MAX_HEIGHT as i64,
        )
        .with_step(1)
        .on_change(move |height| {
            let mut updated = height_preset.clone();
            if let Some(resolution) = &mut updated.resolution {
                resolution.height = height as u32;
            }
            export_preset_update_action(updated)
        });
        format_section = format_section
            .with_row(PropertyRow::new(
                localizer.text("export-width"),
                Box::new(width_input),
            ))
            .with_row(PropertyRow::new(
                localizer.text("export-height"),
                Box::new(height_input),
            ));
    }

    let signal_section = PropertySection::new(localizer.text("export-video-signal"))
        .with_row(PropertyRow::new(
            localizer.text("export-bit-depth"),
            Box::new(bit_depth_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-range"),
            Box::new(video_range_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-chroma"),
            Box::new(chroma_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-alpha"),
            Box::new(alpha_dropdown),
        ));
    let color_section = PropertySection::new(localizer.text("export-color-output"))
        .with_row(PropertyRow::new(
            localizer.text("export-processing-mode"),
            Box::new(color_target_mode_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-target-space"),
            Box::new(color_target_space_dropdown),
        ))
        .with_row(PropertyRow::new(
            localizer.text("export-legalizer"),
            Box::new(legalizer_checkbox),
        ));

    let encoding_section = export_encoding_section(model, localizer);
    let audio_section = export_audio_section(model, localizer);
    let mut queue_section = PropertySection::new(localizer.text("export-queue"));
    if model.jobs.is_empty() {
        queue_section = queue_section.with_row(PropertyRow::new(
            localizer.text("export-jobs"),
            Box::new(Label::new(localizer.text("export-no-jobs")).muted()),
        ));
    } else {
        for job in &model.jobs {
            queue_section = queue_section.with_row(export_job_row(job, localizer));
        }
        queue_section =
            queue_section.with_row(PropertyRow::new("", Box::new(clear_terminal_button)));
    }

    let panel = PropertyPanel::new(localizer.text("panel-export"))
        .with_subtitle({
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("count", model.queue_count as i64);
            localizer.format("export-queued-jobs", Some(&args))
        })
        .with_section(
            PropertySection::new(localizer.text("export-preset"))
                .with_row(PropertyRow::new(
                    localizer.text("export-preset"),
                    Box::new(preset_dropdown),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-details"),
                        Box::new(
                            Label::new(export_preset_summary(selected_preset, localizer))
                                .muted()
                                .wrapped(),
                        ),
                    )
                    .with_height(72.0),
                ),
        )
        .with_section(
            PropertySection::new(localizer.text("export-input"))
                .with_row(PropertyRow::new(
                    localizer.text("export-sequence"),
                    Box::new(sequence_dropdown),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-summary"),
                    Box::new(Label::new(sequence_summary).muted()),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-range"),
                    Box::new(range_dropdown),
                )),
        )
        .with_section(
            PropertySection::new(localizer.text("export-output"))
                .with_row(PropertyRow::new(
                    localizer.text("export-path"),
                    Box::new(output_row),
                ))
                .with_row(PropertyRow::new("", Box::new(replace_checkbox)))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-status"),
                        Box::new(Label::new(status_text).muted().wrapped()),
                    )
                    .with_content_height(),
                )
                .with_row(PropertyRow::new("", Box::new(enqueue_button))),
        )
        .with_section(queue_section)
        .with_section(format_section);
    let panel = if metadata_enabled {
        panel.with_section(
            PropertySection::new(localizer.text("export-delivery-metadata"))
                .with_row(PropertyRow::new(
                    localizer.text("export-title"),
                    Box::new(title_input),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-issuer"),
                    Box::new(issuer_input),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-creator"),
                    Box::new(creator_input),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("export-language-short"),
                    Box::new(language_input),
                )),
        )
    } else {
        panel
    };
    panel
        .with_section(color_section)
        .with_section(signal_section)
        .with_section(encoding_section)
        .with_section(audio_section)
        .with_section(
            PropertySection::new(localizer.text("export-broadcast-anc"))
                .with_row(PropertyRow::new(
                    localizer.text("export-select"),
                    Box::new(ancillary_row),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-source"),
                        Box::new(Label::new(ancillary_source).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 2.0),
                )
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-frame-range"),
                        Box::new(Label::new(ancillary_range).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 2.0),
                )
                .with_row(PropertyRow::new(
                    localizer.text("export-frame-rate-packets"),
                    Box::new(Label::new(ancillary_cadence).muted()),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-qualification"),
                        Box::new(Label::new(ancillary_readiness).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 5.0),
                ),
        )
        .with_section(
            PropertySection::new(localizer.text("export-regulatory-pse"))
                .with_row(PropertyRow::new(
                    localizer.text("export-select"),
                    Box::new(pse_row),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-analyzer"),
                        Box::new(Label::new(pse_identity).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 2.0),
                )
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-status"),
                        Box::new(Label::new(pse_status).muted().wrapped()),
                    )
                    .with_height(current_theme().spacing.interact_height * 3.0),
                ),
        )
        .with_section(
            PropertySection::new(localizer.text("export-dynamic-hdr-delivery"))
                .with_row(PropertyRow::new(
                    localizer.text("export-intent"),
                    Box::new(dynamic_hdr_dropdown),
                ))
                .with_row(PropertyRow::new(
                    "Program",
                    Box::new(
                        Label::new({
                            let mut args = fluent_bundle::FluentArgs::new();
                            args.set("count", model.dynamic_hdr.program_count as i64);
                            localizer.format("export-hdr-program-count", Some(&args))
                        })
                        .muted(),
                    ),
                ))
                .with_row(
                    PropertyRow::new(
                        localizer.text("export-qualification-status"),
                        Box::new(Label::new(model.dynamic_hdr.readiness.clone()).muted().wrapped()),
                    )
                    .with_height(58.0),
                ),
        )
}

fn export_job_row(job: &ExportJobModel, localizer: &Localizer) -> PropertyRow {
    let mut summary_children = vec![
        FlexChild::fixed(Box::new(
            Label::new(job.title.clone()).wrapped().with_padding(0.0, 0.0),
        )),
        FlexChild::fixed(Box::new(
            Label::new(format!("{} / {}%", job.status, job.progress_percent))
                .muted()
                .wrapped()
                .with_padding(0.0, 0.0),
        )),
    ];
    if let Some(color_diagnostics) = &job.color_diagnostics {
        summary_children.push(FlexChild::fixed(Box::new(
            Label::new(color_diagnostics.clone()).muted().wrapped().with_padding(0.0, 0.0),
        )));
    }
    if let Some(broadcast_qc) = &job.broadcast_qc {
        summary_children.push(FlexChild::fixed(Box::new(
            Label::new(broadcast_qc.clone()).muted().wrapped().with_padding(0.0, 0.0),
        )));
    }
    summary_children.push(FlexChild::fixed(Box::new(
        Label::new(job.output_path.display().to_string())
            .muted()
            .wrapped()
            .with_padding(0.0, 0.0),
    )));
    if job.can_retry {
        let retry = AppIcon::Redo
            .text_button_or_label(localizer.text("export-retry"))
            .on_click(crate::app::ui_actions::export_retry_action(job.id, None));
        let retry_as = AppIcon::Folder
            .text_button_or_label(localizer.text("export-retry-as"))
            .on_click(app_shell_export_output_dialog_action(
                ExportOutputDialogPayload {
                    default_file_name: job.title.clone(),
                    extension: job
                        .output_path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .unwrap_or_default()
                        .to_owned(),
                    retry_job_id: Some(job.id),
                },
            ));
        summary_children.push(FlexChild::fixed(Box::new(retry)));
        summary_children.push(FlexChild::fixed(Box::new(retry_as)));
    } else if job.is_completed {
        let reveal = AppIcon::FolderOpenFilled
            .text_button_or_label(localizer.text("export-reveal"))
            .on_click(app_shell_reveal_in_file_manager_action(
                AppShellRevealInFileManagerPayload { path: job.output_path.clone() },
            ));
        summary_children.push(FlexChild::fixed(Box::new(reveal)));
    }
    if job.can_cancel {
        let cancel = AppIcon::Trash
            .text_button_or_label(localizer.text("export-cancel"))
            .on_click(export_cancel_action(job.id));
        summary_children.insert(2, FlexChild::fixed(Box::new(cancel)));
    }
    let summary = FlexContainer::column(summary_children).with_gap(4.0);
    PropertyRow::new(localizer.text("export-job"), Box::new(summary)).with_content_height()
}

pub(super) fn export_job_broadcast_qc_label(
    report: Option<&mondrian_broadcast::BroadcastQcReport>,
    localizer: &Localizer,
) -> Option<String> {
    use mondrian_broadcast::BroadcastQcVerdict;
    let report = report?;
    let coverage = match (report.first_frame, report.last_frame) {
        (Some(first), Some(last)) => format!("{first}..={last}"),
        _ => localizer.text("export-diagnostic-none"),
    };
    let verdict = localizer.text(match report.verdict {
        BroadcastQcVerdict::Pass => "export-diagnostic-pass",
        BroadcastQcVerdict::Warn => "export-diagnostic-warn",
        BroadcastQcVerdict::Fail => "export-diagnostic-fail",
        BroadcastQcVerdict::Incomplete => "export-diagnostic-incomplete",
    });
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("profile", report.profile_id.as_str());
    args.set("edition", report.profile_edition.as_str());
    args.set("verdict", verdict);
    args.set("coverage", coverage);
    args.set("frames", report.analyzed_frames.to_string());
    args.set("findings", report.finding_count.to_string());
    args.set("retained", report.findings.len().to_string());
    args.set("overflow", report.overflow_count.to_string());
    args.set("obligations", report.obligations.len().to_string());
    args.set(
        "complete",
        localizer.text(if report.complete {
            "export-diagnostic-complete"
        } else {
            "export-diagnostic-incomplete"
        }),
    );
    Some(localizer.format("export-broadcast-qc-summary", Some(&args)))
}

pub(super) fn export_job_color_diagnostics_label(
    diagnostics: ExportJobColorDiagnostics,
    localizer: &Localizer,
) -> Option<String> {
    let report = diagnostics.health_report("export-panel")?;
    let summary = report.summary;
    let asset_issue_tags = color_issue_aggregate_tags(&summary.asset_issue_summary);
    let mut asset_args = fluent_bundle::FluentArgs::new();
    asset_args.set("count", summary.asset_issue_summary.diagnostics.to_string());
    asset_args.set(
        "issues",
        if asset_issue_tags.is_empty() {
            localizer.text("export-diagnostic-none")
        } else {
            asset_issue_tags.join(" ")
        },
    );
    let asset_issue_segment = localizer.format("export-color-assets-summary", Some(&asset_args));
    let root_causes = if report.root_causes.is_empty() {
        localizer.text("export-diagnostic-none")
    } else {
        report
            .root_causes
            .iter()
            .map(|root| {
                if root.severity == ExportColorHealthSeverity::Warn {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("code", root.code);
                    localizer.format("export-diagnostic-warning-code", Some(&args))
                } else {
                    root.code.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let actions = if report.actions.is_empty() {
        localizer.text("export-diagnostic-none")
    } else {
        report.actions.iter().map(|action| action.code).collect::<Vec<_>>().join(" ")
    };
    // The strict health report covers both color-path checks and a zero-transfer
    // GPU scheduling objective. Show them separately so valid CPU/encoder
    // transfers do not appear to be failed color output.
    let check_verdict = |scheduling: bool| {
        let severity = report
            .checks
            .iter()
            .filter(|check| {
                (check.area == mondrian_export::ExportColorHealthArea::StageScheduling)
                    == scheduling
            })
            .map(|check| check.severity)
            .max_by_key(|severity| match severity {
                ExportColorHealthSeverity::Pass => 0,
                ExportColorHealthSeverity::Warn => 1,
                ExportColorHealthSeverity::Fail => 2,
            })
            .unwrap_or(ExportColorHealthSeverity::Pass);
        localizer.text(match severity {
            ExportColorHealthSeverity::Pass => "export-diagnostic-pass",
            ExportColorHealthSeverity::Warn => "export-diagnostic-warn",
            ExportColorHealthSeverity::Fail => "export-diagnostic-fail",
        })
    };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("color_verdict", check_verdict(false));
    args.set("scheduling_verdict", check_verdict(true));
    args.set("assets", asset_issue_segment);
    args.set("causes", root_causes);
    args.set("actions", actions);
    args.set("frames", summary.diagnosed_frames.to_string());
    args.set("metadata", summary.detected_metadata.to_string());
    args.set("overrides", summary.override_count.to_string());
    args.set("policy", summary.policy_assumptions.to_string());
    args.set("data", summary.data_textures.to_string());
    args.set("rejected", summary.policy_rejections.to_string());
    args.set("checks", report.checks.len().to_string());
    args.set("cpu_in", summary.cpu_input_stages.to_string());
    args.set("cpu_out", summary.cpu_output_stages.to_string());
    args.set("gpu", summary.gpu_color_stages.to_string());
    args.set("blockers", summary.gpu_blockers.to_string());
    args.set("transfer", summary.transfer_stages.to_string());
    args.set(
        "shader",
        summary.gpu_blocker_breakdown.shader_module_not_prepared.to_string(),
    );
    args.set(
        "resource",
        summary.gpu_blocker_breakdown.ocio_resource_bind_group_not_prepared.to_string(),
    );
    args.set(
        "wrapper",
        summary.gpu_blocker_breakdown.fullscreen_wrapper_not_prepared.to_string(),
    );
    args.set(
        "pipeline",
        summary.gpu_blocker_breakdown.render_pipeline_not_prepared.to_string(),
    );
    args.set("float", summary.float_linear_composites.to_string());
    args.set("legacy", summary.legacy_rgba8_composites.to_string());
    args.set("reasons", summary.legacy_reason_total.to_string());
    Some(localizer.format("export-color-health-summary", Some(&args)))
}

pub(super) fn color_issue_summary_tags(summary: &VideoColorDiagnosticIssueSummary) -> Vec<String> {
    let mut tags = Vec::new();
    push_issue_metric(&mut tags, "missing-cicp", summary.missing_cicp_tags);
    push_issue_metric(&mut tags, "unsupported-cicp", summary.unsupported_cicp_tags);
    push_issue_metric(&mut tags, "decoder", summary.decoder_unavailable);
    push_issue_metric(&mut tags, "partial-cicp", summary.partial_cicp_tags);
    push_issue_metric(
        &mut tags,
        "hint-conflict",
        summary.metadata_hint_overrides_cicp_tags,
    );
    push_issue_metric(&mut tags, "multi-hint", summary.multiple_metadata_hints);
    push_issue_metric(&mut tags, "ignored-hints", summary.ignored_metadata_hints);
    push_issue_metric(&mut tags, "metadata-hints", summary.metadata_hint_count);
    push_issue_metric(&mut tags, "hdr", summary.hdr_side_data_count);
    if summary.has_raw_cicp_metadata {
        tags.push("raw-cicp".to_owned());
    }
    if summary.has_icc_profile {
        tags.push("icc".to_owned());
    }
    tags
}

fn color_issue_aggregate_tags(summary: &VideoColorDiagnosticIssueAggregate) -> Vec<String> {
    let mut tags = Vec::new();
    push_issue_metric(&mut tags, "warn", summary.diagnostics_with_warnings);
    push_issue_metric(&mut tags, "missing-cicp", summary.missing_cicp_tags);
    push_issue_metric(&mut tags, "unsupported-cicp", summary.unsupported_cicp_tags);
    push_issue_metric(&mut tags, "decoder", summary.decoder_unavailable);
    push_issue_metric(
        &mut tags,
        "hint-conflict",
        summary.metadata_hint_overrides_cicp_tags,
    );
    push_issue_metric(&mut tags, "multi-hint", summary.multiple_metadata_hints);
    push_issue_metric(&mut tags, "partial-cicp", summary.partial_cicp_tags);
    push_issue_metric(&mut tags, "hdr", summary.hdr_side_data_count);
    tags
}

fn push_issue_metric(tags: &mut Vec<String>, label: &str, value: u64) {
    if value > 0 {
        tags.push(format!("{label} {value}"));
    }
}

pub(super) fn export_default_file_name(preset: Option<&ExportPreset>) -> String {
    format!(
        "mondrian-export.{}",
        preset.map(export_preset_extension).unwrap_or("mp4")
    )
}

pub(super) fn export_preset_summary(
    preset: Option<&ExportPreset>,
    localizer: &Localizer,
) -> String {
    let Some(preset) = preset else {
        return localizer.text("export-status-no-presets");
    };
    let resolution = preset
        .resolution
        .as_ref()
        .map(|resolution| format!("{}x{}", resolution.width, resolution.height))
        .unwrap_or_else(|| localizer.text("export-follow-sequence"));
    if let Some(delivery) = preset.professional_delivery() {
        let (profile, layout, essence) = match delivery.profile {
            ProfessionalDeliveryProfile::ImfAppProResRdd45_1080p25 => (
                "IMF RDD 45",
                localizer.text("export-directory-package"),
                localizer.text("export-essence-prores"),
            ),
            ProfessionalDeliveryProfile::As11X9NabaHd720p5994 => (
                "AMWA AS-11 X9",
                localizer.text("export-op1a-mxf-file"),
                localizer.text("export-essence-avc"),
            ),
            ProfessionalDeliveryProfile::SmpteDcp2kFlat24 => (
                "SMPTE DCP 2K Flat",
                localizer.text("export-directory-package"),
                localizer.text("export-essence-jpeg2000"),
            ),
        };
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("resolution", resolution);
        args.set("profile", profile);
        args.set("essence", essence);
        args.set(
            "frame_rate",
            export_frame_rate_label(preset.frame_rate, localizer),
        );
        args.set("layout", layout);
        args.set("extension", export_preset_extension(preset));
        return localizer.format("export-summary-professional", Some(&args));
    }
    if matches!(&preset.artifact, ExportArtifactEncoding::AudioStems { .. }) {
        return localizer.text("export-summary-audio-stems");
    }
    let Some(media) = preset.media_file() else {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("resolution", resolution);
        args.set(
            "format",
            preset
                .image_sequence_format()
                .map(|format| export_image_sequence_format_label(format, localizer))
                .unwrap_or_else(|| localizer.text("export-image-sequence-directory")),
        );
        args.set(
            "alpha",
            export_alpha_mode_label(preset.alpha_mode, localizer),
        );
        args.set(
            "color",
            export_color_target_label(preset.color_target, localizer),
        );
        args.set(
            "frame_rate",
            export_frame_rate_label(preset.frame_rate, localizer),
        );
        args.set("extension", export_preset_extension(preset));
        return localizer.format("export-summary-image-sequence", Some(&args));
    };
    let bitrate = match &media.video {
        VideoCodecConfig::H264 { rate_control, .. } => {
            export_rate_control_label(*rate_control, localizer)
        }
        VideoCodecConfig::Hevc { rate_control, .. } => {
            export_rate_control_label(*rate_control, localizer)
        }
        VideoCodecConfig::Av1 { rate_control, .. } => {
            export_rate_control_label(*rate_control, localizer)
        }
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. } => localizer.text("export-fixed-profile-class"),
        VideoCodecConfig::Gif { colors, dither } => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("colors", *colors as i64);
            args.set(
                "dither",
                localizer.text(if *dither { "export-on" } else { "export-off" }),
            );
            localizer.format("export-gif-rate-control", Some(&args))
        }
    };
    let audio = match media.audio {
        AudioCodecConfig::Disabled => localizer.text("export-no-audio"),
        AudioCodecConfig::Aac { bitrate_kbps } => format!("AAC {bitrate_kbps} kbps"),
        AudioCodecConfig::Pcm { bit_depth } => {
            localizer.format_text("export-pcm-depth", "bits", &bit_depth.to_string())
        }
        AudioCodecConfig::Mp3 { bitrate_kbps } => format!("MP3 {bitrate_kbps} kbps"),
    };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("resolution", resolution);
    args.set("codec", export_video_codec_label(&media.video));
    args.set("bitrate", bitrate);
    args.set(
        "color",
        export_color_target_label(preset.color_target, localizer),
    );
    args.set(
        "bit_depth",
        export_bit_depth_label(preset.video_signal.bit_depth, localizer),
    );
    args.set(
        "range",
        export_video_range_label(preset.video_signal.range, localizer),
    );
    args.set(
        "chroma",
        export_chroma_label(preset.video_signal.chroma_sampling),
    );
    args.set(
        "alpha",
        export_alpha_mode_label(preset.alpha_mode, localizer),
    );
    args.set("audio", audio);
    args.set("extension", export_preset_extension(preset));
    localizer.format("export-summary-media", Some(&args))
}

fn export_rate_control_label(
    rate_control: mondrian_export::preset::VideoRateControl,
    localizer: &Localizer,
) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("crf", rate_control.crf as i64);
    match rate_control.max_bitrate_kbps {
        Some(max_bitrate) => {
            args.set("max", max_bitrate as i64);
            localizer.format("export-rate-control-max", Some(&args))
        }
        None => localizer.format("export-rate-control", Some(&args)),
    }
}

pub(super) fn export_range_label(range: TimelineExportRange, localizer: &Localizer) -> String {
    localizer.text(match range {
        TimelineExportRange::SequenceInOut => "export-range-in-out",
        TimelineExportRange::EntireSequence => "export-range-entire",
        TimelineExportRange::WorkArea { .. } => "export-range-work-area",
    })
}

pub(super) fn export_job_title(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

pub(super) fn export_job_status_label(
    status: &JobStatus,
    progress: ExportProgress,
    localizer: &Localizer,
) -> String {
    match status {
        JobStatus::Pending => localizer.text("export-job-pending"),
        JobStatus::Running { phase } => match progress.detail {
            ExportProgressDetail::Frames { completed, total }
                if *phase == ExportProgressPhase::Rendering =>
            {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("completed", completed as i64);
                args.set("total", total as i64);
                localizer.format("export-job-rendering-progress", Some(&args))
            }
            _ => localizer.text(export_progress_phase_message_id(*phase)),
        },
        JobStatus::Cancelling { .. } => localizer.text("export-job-cancelling"),
        JobStatus::Completed => localizer.text("export-job-completed"),
        JobStatus::Failed(failure) => {
            localizer.format_text("export-job-failed", "detail", &failure.detail)
        }
        JobStatus::Cancelled => localizer.text("export-job-cancelled"),
    }
}

fn export_encoding_section(model: &ExportPanelModel, localizer: &Localizer) -> PropertySection {
    let media = model.preset.media_file();
    let mut encoding_section = PropertySection::new(localizer.text("export-encoding-parameters"));
    if let Some((rate_control, max_crf)) =
        media.and_then(|media| export_video_rate_control(&media.video))
    {
        let crf_preset = model.preset.clone();
        let crf_input = NumberInput::new(rate_control.crf as i64, 0, max_crf as i64)
            .with_step(1)
            .on_change(move |crf| {
                let mut updated = rate_control;
                updated.crf = crf as u8;
                export_preset_update_action(export_with_rate_control(crf_preset.clone(), updated))
            });
        let max_bitrate_preset = model.preset.clone();
        let max_bitrate_input = NumberInput::new(
            rate_control.max_bitrate_kbps.unwrap_or_default() as i64,
            0,
            2_000_000,
        )
        .with_step(100)
        .on_change(move |max_bitrate| {
            let mut updated = rate_control;
            let value = max_bitrate as u32;
            updated.max_bitrate_kbps = (value > 0).then_some(value);
            export_preset_update_action(export_with_rate_control(
                max_bitrate_preset.clone(),
                updated,
            ))
        });
        let buffer_preset = model.preset.clone();
        let buffer_input = NumberInput::new(
            rate_control.buffer_size_kbits.unwrap_or_default() as i64,
            0,
            4_000_000,
        )
        .with_step(100)
        .on_change(move |buffer_size| {
            let mut updated = rate_control;
            let value = buffer_size as u32;
            updated.buffer_size_kbits = (value > 0).then_some(value);
            export_preset_update_action(export_with_rate_control(buffer_preset.clone(), updated))
        });
        encoding_section = encoding_section
            .with_row(PropertyRow::new("CRF", Box::new(crf_input)))
            .with_row(PropertyRow::new(
                localizer.text("export-max-bitrate"),
                Box::new(max_bitrate_input),
            ))
            .with_row(PropertyRow::new(
                localizer.text("export-vbv-buffer"),
                Box::new(buffer_input),
            ));

        match media.map(|media| media.video_coding) {
            Some(VideoCodingStructure::H26xLongGop {
                keyframe_interval_seconds,
                max_b_frames,
                closed_gop,
                scene_cut,
            }) => {
                let keyframe_preset = model.preset.clone();
                let keyframe_input = NumberInput::new(keyframe_interval_seconds as i64, 1, 10)
                    .with_step(1)
                    .on_change(move |seconds| {
                        let mut updated = keyframe_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::H26xLongGop {
                                keyframe_interval_seconds,
                                ..
                            } = &mut media.video_coding
                        {
                            *keyframe_interval_seconds = seconds as u16;
                        }
                        export_preset_update_action(updated)
                    });
                let b_frame_preset = model.preset.clone();
                let b_frame_input = NumberInput::new(max_b_frames as i64, 0, 4)
                    .with_step(1)
                    .on_change(move |frames| {
                        let mut updated = b_frame_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::H26xLongGop { max_b_frames, .. } =
                                &mut media.video_coding
                        {
                            *max_b_frames = frames as u8;
                        }
                        export_preset_update_action(updated)
                    });
                let closed_preset = model.preset.clone();
                let closed_checkbox =
                    Checkbox::new(localizer.text("export-closed-gop"), closed_gop).on_change(
                        move |enabled| {
                            let mut updated = closed_preset.clone();
                            if let Some(media) = updated.media_file_mut()
                                && let VideoCodingStructure::H26xLongGop { closed_gop, .. } =
                                    &mut media.video_coding
                            {
                                *closed_gop = enabled;
                            }
                            export_preset_update_action(updated)
                        },
                    );
                let scene_cut_preset = model.preset.clone();
                let scene_cut_checkbox = Checkbox::new(
                    localizer.text("export-scene-cut-keyframes"),
                    scene_cut == VideoSceneCutPolicy::Adaptive,
                )
                .on_change(move |enabled| {
                    let mut updated = scene_cut_preset.clone();
                    if let Some(media) = updated.media_file_mut()
                        && let VideoCodingStructure::H26xLongGop { scene_cut, .. } =
                            &mut media.video_coding
                    {
                        *scene_cut = if enabled {
                            VideoSceneCutPolicy::Adaptive
                        } else {
                            VideoSceneCutPolicy::Disabled
                        };
                    }
                    export_preset_update_action(updated)
                });
                encoding_section = encoding_section
                    .with_row(PropertyRow::new(
                        localizer.text("export-keyframe-interval"),
                        Box::new(keyframe_input),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("export-max-b-frames"),
                        Box::new(b_frame_input),
                    ))
                    .with_row(PropertyRow::new("GOP", Box::new(closed_checkbox)))
                    .with_row(PropertyRow::new(
                        localizer.text("export-scene-cut"),
                        Box::new(scene_cut_checkbox),
                    ));
            }
            Some(VideoCodingStructure::Av1RandomAccess {
                keyframe_interval_seconds,
                lookahead_frames,
            }) => {
                let keyframe_preset = model.preset.clone();
                let keyframe_input = NumberInput::new(keyframe_interval_seconds as i64, 1, 10)
                    .with_step(1)
                    .on_change(move |seconds| {
                        let mut updated = keyframe_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::Av1RandomAccess {
                                keyframe_interval_seconds,
                                ..
                            } = &mut media.video_coding
                        {
                            *keyframe_interval_seconds = seconds as u16;
                        }
                        export_preset_update_action(updated)
                    });
                let lookahead_preset = model.preset.clone();
                let lookahead_input = NumberInput::new(lookahead_frames as i64, 0, 120)
                    .with_step(1)
                    .on_change(move |frames| {
                        let mut updated = lookahead_preset.clone();
                        if let Some(media) = updated.media_file_mut()
                            && let VideoCodingStructure::Av1RandomAccess {
                                lookahead_frames, ..
                            } = &mut media.video_coding
                        {
                            *lookahead_frames = frames as u16;
                        }
                        export_preset_update_action(updated)
                    });
                encoding_section = encoding_section
                    .with_row(PropertyRow::new(
                        localizer.text("export-keyframe-interval"),
                        Box::new(keyframe_input),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("export-lookahead-frames"),
                        Box::new(lookahead_input),
                    ));
            }
            Some(VideoCodingStructure::IntraOnly) | None => {}
        }
    } else if let Some(VideoCodecConfig::Gif { colors, dither }) =
        media.map(|media| media.video.clone())
    {
        let colors_preset = model.preset.clone();
        let colors_input =
            NumberInput::new(colors as i64, 2, 256).with_step(1).on_change(move |colors| {
                let mut updated = colors_preset.clone();
                if let Some(media) = updated.media_file_mut()
                    && let VideoCodecConfig::Gif { colors: current, .. } = &mut media.video
                {
                    *current = colors as u16;
                }
                export_preset_update_action(updated)
            });
        let dither_preset = model.preset.clone();
        let dither_checkbox = Checkbox::new(localizer.text("export-palette-dither"), dither)
            .on_change(move |enabled| {
                let mut updated = dither_preset.clone();
                if let Some(media) = updated.media_file_mut()
                    && let VideoCodecConfig::Gif { dither, .. } = &mut media.video
                {
                    *dither = enabled;
                }
                export_preset_update_action(updated)
            });
        encoding_section = encoding_section
            .with_row(PropertyRow::new(
                localizer.text("export-palette-colors"),
                Box::new(colors_input),
            ))
            .with_row(PropertyRow::new(
                localizer.text("export-dither"),
                Box::new(dither_checkbox),
            ));
    } else {
        encoding_section = encoding_section.with_row(PropertyRow::new(
            localizer.text("export-controls"),
            Box::new(Label::new(localizer.text("export-fixed-profile")).muted()),
        ));
    }

    encoding_section
}

fn export_audio_section(model: &ExportPanelModel, localizer: &Localizer) -> PropertySection {
    let media = model.preset.media_file();
    let professional = model.preset.professional_delivery();
    let audio_codec_dropdown = Dropdown::new(
        media
            .map(|media| export_audio_codec_label(&media.audio, localizer))
            .or_else(|| professional.map(|_| localizer.text("export-professional-pcm")))
            .unwrap_or_else(|| localizer.text("export-no-audio-image-sequence")),
        export_audio_codec_items(&model.preset, localizer),
    )
    .with_max_visible_items(4)
    .enabled(media.is_some() && professional.is_none());
    let mut audio_section =
        PropertySection::new(localizer.text("export-audio")).with_row(PropertyRow::new(
            localizer.text("export-codec"),
            Box::new(audio_codec_dropdown),
        ));
    match media.map(|media| media.audio.clone()) {
        None | Some(AudioCodecConfig::Disabled) => {}
        Some(AudioCodecConfig::Aac { bitrate_kbps })
        | Some(AudioCodecConfig::Mp3 { bitrate_kbps }) => {
            let bitrate_preset = model.preset.clone();
            let bitrate_input = NumberInput::new(bitrate_kbps as i64, 1, 1_536)
                .with_step(8)
                .on_change(move |bitrate| {
                    let mut updated = bitrate_preset.clone();
                    if let Some(media) = updated.media_file_mut() {
                        match &mut media.audio {
                            AudioCodecConfig::Aac { bitrate_kbps }
                            | AudioCodecConfig::Mp3 { bitrate_kbps } => {
                                *bitrate_kbps = bitrate as u32;
                            }
                            AudioCodecConfig::Disabled | AudioCodecConfig::Pcm { .. } => {}
                        }
                    }
                    export_preset_update_action(updated)
                });
            audio_section = audio_section.with_row(PropertyRow::new(
                localizer.text("export-audio-bitrate"),
                Box::new(bitrate_input),
            ));
        }
        Some(AudioCodecConfig::Pcm { bit_depth }) => {
            let items = [16u8, 24, 32]
                .into_iter()
                .map(|candidate| {
                    let mut updated = model.preset.clone();
                    if let Some(media) = updated.media_file_mut() {
                        media.audio = AudioCodecConfig::Pcm { bit_depth: candidate };
                    }
                    MenuItem::new(
                        localizer.format_text(
                            "export-integer-depth",
                            "bits",
                            &candidate.to_string(),
                        ),
                        export_preset_update_action(updated),
                    )
                })
                .collect();
            audio_section = audio_section.with_row(PropertyRow::new(
                localizer.text("export-sample-depth"),
                Box::new(
                    Dropdown::new(
                        localizer.format_text(
                            "export-integer-depth",
                            "bits",
                            &bit_depth.to_string(),
                        ),
                        items,
                    )
                    .with_max_visible_items(3),
                ),
            ));
        }
    }

    audio_section
}
