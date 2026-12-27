use super::*;

#[test]
fn ffmpeg_audio_output_lowering_rejects_unnegotiated_layouts() {
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Mono),
        Some("mono")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Stereo),
        Some("stereo")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Surround51Side),
        Some("5.1(side)")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Surround51Back),
        Some("5.1")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::Surround71),
        Some("7.1")
    );
    assert_eq!(
        ffmpeg_audio_channel_layout(AudioChannelLayout::discrete(8).expect("discrete layout")),
        None
    );
}

#[test]
fn ffmpeg_codec_args_lower_profiles_and_vbv_without_ambiguous_bitrate_mode() {
    let mut h264 = Command::new("ffmpeg");
    apply_video_codec_args(
        &mut h264,
        &VideoCodecConfig::H264 {
            profile: crate::preset::H264Profile::High,
            rate_control: VideoRateControl::constrained_quality(18, 8_000, 16_000),
        },
        crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames: 60,
            max_b_frames: 3,
            closed_gop: true,
            scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx264,
    );
    let h264_args = h264
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(h264_args.windows(2).any(|pair| pair == ["-profile:v", "high"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-maxrate", "8000k"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-bufsize", "16000k"]));
    assert!(!h264_args.iter().any(|arg| arg == "-b:v"));
    assert!(h264_args.windows(2).any(|pair| pair == ["-g", "60"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-bf", "3"]));
    assert!(h264_args.windows(2).any(|pair| pair == ["-flags", "+cgop"]));

    let mut hevc = Command::new("ffmpeg");
    apply_video_codec_args(
        &mut hevc,
        &VideoCodecConfig::Hevc {
            profile: HevcProfile::Main10,
            rate_control: VideoRateControl::constant_quality(20),
        },
        crate::video_encoding::ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames: 50,
            max_b_frames: 2,
            closed_gop: true,
            scene_cut: crate::video_encoding::VideoSceneCutPolicy::Adaptive,
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx265,
    );
    let hevc_args = hevc
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(hevc_args.windows(2).any(|pair| pair == ["-c:v", "libx265"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-profile:v", "main10"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-crf", "20"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-g", "50"]));
    assert!(hevc_args.windows(2).any(|pair| pair == ["-bf", "2"]));
}

#[test]
fn export_video_signal_args_bind_bit_depth_range_and_matrix_conversion() {
    let mut settings = mondrian_timeline::sequence::SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;

    let mut cmd = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut cmd, &settings, &delivery);
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().to_string()).collect::<Vec<_>>();

    assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "yuv420p10le"]));
    assert!(args.windows(2).any(|pair| pair == ["-color_range", "tv"]));
    assert!(args.windows(2).any(|pair| {
            pair[0] == "-vf"
                && pair[1]
                    == "scale=iw:ih:in_range=full:out_range=limited:out_color_matrix=bt2020,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,setsar=1/1"
        }));
    assert!(args.windows(2).any(|pair| pair == ["-field_order", "progressive"]));
}

#[test]
fn prores_xq_keeps_legal_twelve_bit_delivery_separate_from_encoder_input() {
    let settings = SequenceSettings::default();
    let delivery = crate::delivery::resolve_export_delivery(
        &crate::preset::ExportPreset::prores_4444_alpha(),
        &settings,
        &mondrian_core::ProjectColorEnvironment::default(),
    )
    .expect("valid ProRes 4444 XQ delivery");
    assert_eq!(delivery.bit_depth, DeliveryBitDepth::Twelve);
    assert_eq!(delivery.video_range, VideoRange::Legal);
    assert_eq!(delivery.pixel_format, "yuva444p12le");
    let mut command = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut command, &settings, &delivery);
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-color_range", "tv"]));
    #[cfg(target_os = "macos")]
    assert!(args.windows(2).any(|pair| pair == ["-pix_fmt", "ayuv64le"]));
}

#[test]
fn interlaced_signal_args_and_validation_share_tff_contract() {
    let settings = SequenceSettings {
        frame_rate: Rational::FPS_25,
        field_order: mondrian_core::timeline_data::FieldOrder::UpperFirst,
        ..SequenceSettings::default()
    };
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv422,
        "yuv422p10le",
    );
    delivery.field_order = mondrian_core::timeline_data::FieldOrder::UpperFirst;
    delivery.artifact = ResolvedExportArtifactEncoding::MediaFile {
        container: Container::Mov,
        video: VideoCodecConfig::ProRes { profile: crate::preset::ProResProfile::Hq },
        audio: AudioCodecConfig::Pcm { bit_depth: 24 },
    };

    let mut cmd = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut cmd, &settings, &delivery);
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-field_order", "tt"]));
    assert!(args.windows(2).any(|pair| pair == ["-top", "1"]));
    assert!(args.windows(2).any(|pair| pair == ["-flags", "+ildct+ilme"]));
    assert!(args
        .windows(2)
        .any(|pair| { pair[0] == "-vf" && pair[1].contains("out_color_matrix=bt709:interl=1") }));

    let expected = expected_export_video_signal(&settings, &delivery)
        .expect("qualified TFF signal expectation");
    assert_eq!(expected.field_order.as_deref(), Some("tt"));
}

#[test]
fn color_tag_args_use_export_output_color_space() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;
    let mut cmd = Command::new("ffmpeg");
    apply_export_video_signal_args(&mut cmd, &settings, &delivery);
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().to_string()).collect::<Vec<_>>();

    assert!(args.windows(2).any(|pair| pair == ["-color_primaries", "bt2020"]));
    assert!(args.windows(2).any(|pair| pair == ["-color_trc", "smpte2084"]));
    assert!(args.windows(2).any(|pair| pair == ["-colorspace", "bt2020nc"]));
}

#[test]
fn encoder_signal_params_write_vui_tags_and_merge_hdr_metadata() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    settings.delivery.hdr_mastering_display =
        Some(mondrian_core::VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    settings.delivery.hdr_content_light =
        Some(mondrian_core::VideoContentLightMetadata::rec2100_1000_nit_reference());
    settings.delivery.static_hdr_metadata_policy = StaticHdrMetadataPolicy::WriteAuthored;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;

    let mut cmd = Command::new("ffmpeg");
    apply_encoder_signal_params(
        &mut cmd,
        &crate::preset::VideoCodecConfig::Hevc {
            profile: crate::preset::HevcProfile::Main10,
            rate_control: VideoRateControl::constant_quality(20),
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx265,
        &settings,
        &delivery,
    )
    .expect("valid encoder signal params");
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], "-x265-params");
    assert!(
        args[1].contains("colorprim=bt2020"),
        "VUI primaries must reach the bitstream"
    );
    assert!(args[1].contains("transfer=smpte2084"));
    assert!(args[1].contains("colormatrix=bt2020nc"));
    assert!(args[1].contains("keyint=50:min-keyint=50:bframes=3"));
    assert!(args[1].contains("scenecut=0:open-gop=0"));
    assert!(args[1].contains("master-display="));
    assert!(args[1].contains(":max-cll="));

    let mut cmd = Command::new("ffmpeg");
    apply_encoder_signal_params(
        &mut cmd,
        &crate::preset::VideoCodecConfig::H264 {
            profile: crate::preset::H264Profile::High,
            rate_control: VideoRateControl::constant_quality(20),
        },
        crate::hardware_encoding::ResolvedVideoEncoder::Libx264,
        &settings,
        &delivery,
    )
    .expect("valid encoder signal params");
    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], "-x264-params");
    assert!(args[1].contains("keyint=50:min-keyint=50:bframes=3"));
    assert!(args[1].contains("scenecut=0:open-gop=0"));
    assert!(args[1].contains("colorprim=bt2020"));
    assert!(args[1].contains("transfer=smpte2084"));
    assert!(args[1].contains("colormatrix=bt2020nc"));
}

#[test]
fn color_tag_args_skip_camera_log_spaces_without_standard_delivery_tags() {
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Full,
        ExportChromaSampling::Yuv422,
        "yuv422p10le",
    );
    for color_space in [
        ColorSpace::AppleLogBt2020,
        ColorSpace::SonySLog3SGamut3,
        ColorSpace::SonySLog3SGamut3Cine,
        ColorSpace::ArriLogC3WideGamut3,
        ColorSpace::ArriLogC4WideGamut4,
        ColorSpace::CanonLog2CinemaGamutD55,
        ColorSpace::CanonLog3CinemaGamutD55,
        ColorSpace::PanasonicVLogVGamut,
        ColorSpace::RedLog3G10WideGamutRgb,
        ColorSpace::BlackmagicFilmWideGamutGen5,
        ColorSpace::DjiDLogDGamut,
        ColorSpace::DavinciIntermediateWideGamut,
    ] {
        delivery.color_target.color_space = color_space;
        let mut settings = SequenceSettings::default();
        settings.color.program_output.color_space = color_space;
        let mut cmd = Command::new("ffmpeg");
        apply_export_video_signal_args(&mut cmd, &settings, &delivery);

        let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert!(!args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-color_primaries" | "-color_trc" | "-colorspace"
            )
        }));
        assert!(args.iter().any(|arg| arg == "-vf"));
    }
}

#[test]
fn srgb_yuv_delivery_uses_bt709_matrix_without_relabeling_transfer() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Srgb;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    delivery.color_target.color_space = ColorSpace::Srgb;
    let mut cmd = Command::new("ffmpeg");

    apply_export_video_signal_args(&mut cmd, &settings, &delivery);

    let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-color_trc", "iec61966-2-1"]));
    assert!(args.windows(2).any(|pair| pair == ["-colorspace", "bt709"]));
    assert!(args
        .windows(2)
        .any(|pair| { pair[0] == "-vf" && pair[1].contains("out_color_matrix=bt709") }));
}

#[test]
fn post_encode_expectations_come_from_the_same_signal_contract() {
    let mut settings = SequenceSettings::default();
    settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Ten,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p10le",
    );
    delivery.color_target.color_space = ColorSpace::Rec2100Pq;

    let expected =
        expected_export_video_signal(&settings, &delivery).expect("valid PQ signal contract");

    assert_eq!(expected.pixel_format.as_deref(), Some("yuv420p10le"));
    assert_eq!(expected.color_range.as_deref(), Some("tv"));
    assert_eq!(expected.color_primaries.as_deref(), Some("bt2020"));
    assert_eq!(expected.color_transfer.as_deref(), Some("smpte2084"));
    assert_eq!(expected.color_matrix.as_deref(), Some("bt2020nc"));
    assert_eq!(
        expected.sample_aspect_ratio,
        Some(mondrian_core::SampleAspectRatio::SQUARE)
    );
    assert_eq!(expected.field_order.as_deref(), Some("progressive"));
    assert!(!expected.require_color_tags_absent);
    assert_eq!(
        expected.static_hdr_metadata,
        crate::validator::ExpectedStaticHdrMetadata::Absent
    );

    settings.delivery.static_hdr_metadata_policy = StaticHdrMetadataPolicy::WriteAuthored;
    settings.delivery.hdr_mastering_display =
        Some(VideoMasteringDisplayMetadata::rec2100_1000_nit_reference());
    settings.delivery.hdr_content_light =
        Some(VideoContentLightMetadata::rec2100_1000_nit_reference());
    let expected = expected_export_video_signal(&settings, &delivery)
        .expect("valid static HDR metadata contract");
    let crate::validator::ExpectedStaticHdrMetadata::Exact(expected_static_hdr) =
        expected.static_hdr_metadata
    else {
        panic!("post-encode contract must retain authored static HDR metadata");
    };
    assert_eq!(
        expected_static_hdr.content_light,
        VideoContentLightMetadata::rec2100_1000_nit_reference()
    );
    settings.delivery.static_hdr_metadata_policy = StaticHdrMetadataPolicy::Omit;

    settings.color.program_output.color_space = ColorSpace::AppleLogBt2020;
    let mut prores = test_delivery_contract(
        DeliveryBitDepth::Twelve,
        VideoRange::Full,
        ExportChromaSampling::Yuv444,
        "yuv444p12le",
    );
    prores.color_target.color_space = ColorSpace::AppleLogBt2020;
    let expected =
        expected_export_video_signal(&settings, &prores).expect("valid ProRes signal contract");
    assert_eq!(expected.pixel_format.as_deref(), Some("yuv444p12le"));
    let prores_alpha = ResolvedExportDeliveryContract { pixel_format: "yuva444p12le", ..prores };
    let alpha_expected = expected_export_video_signal(&settings, &prores_alpha)
        .expect("valid ProRes alpha signal contract");
    assert_eq!(alpha_expected.pixel_format.as_deref(), Some("yuva444p12le"));
    assert!(expected.require_color_tags_absent);
}

#[test]
fn rec601_delivery_preserves_pal_and_ntsc_signal_tags() {
    let mut delivery = test_delivery_contract(
        DeliveryBitDepth::Eight,
        VideoRange::Legal,
        ExportChromaSampling::Yuv420,
        "yuv420p",
    );
    for (color_space, primaries, transfer, matrix) in [
        (ColorSpace::Rec601Pal, "bt470bg", "bt470bg", "bt470bg"),
        (
            ColorSpace::Rec601Ntsc,
            "smpte170m",
            "smpte170m",
            "smpte170m",
        ),
    ] {
        delivery.color_target.color_space = color_space;
        let mut settings = SequenceSettings::default();
        settings.color.program_output.color_space = color_space;
        let expected = expected_export_video_signal(&settings, &delivery)
            .expect("valid Rec.601 signal contract");
        assert_eq!(expected.color_primaries.as_deref(), Some(primaries));
        assert_eq!(expected.color_transfer.as_deref(), Some(transfer));
        assert_eq!(expected.color_matrix.as_deref(), Some(matrix));

        let mut cmd = Command::new("ffmpeg");
        apply_export_video_signal_args(&mut cmd, &settings, &delivery);
        let args = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert!(args.windows(2).any(|pair| {
            pair[0] == "-vf" && pair[1].contains(&format!("out_color_matrix={matrix}"))
        }));
    }
}
