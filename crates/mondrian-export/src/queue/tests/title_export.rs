use super::*;

#[test]
fn metadata_burn_in_export_reads_names_frame_rate_and_sound_timecode_from_the_queued_snapshot() {
    use mondrian_core::{
        AudioSourceComponentId, AudioSourceTimecode, BasicTitle, SmpteCountingMode,
        TITLE_METADATA_LINE_PATHS,
    };

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("camera.mp4");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/small/h264-bframes.mp4"),
        &path,
    )
    .unwrap();
    let probe = mondrian_media::probe_media_info(&path).unwrap();
    let video = probe.primary_video().unwrap();
    assert!(video.frame_rate_proven);
    let asset = AssetId::new();
    let mut sequence = Sequence::new("Queued title names");
    let time_base = sequence.time_base();
    let start = tt(0, time_base);
    let duration = tt(2, time_base);
    let audio = AssetId::new();
    let component = AudioSourceComponentId::primary();
    let audio_track = sequence.audio_tracks[0].id;
    sequence
        .add_media_audio_clip(
            audio_track,
            Clip::new(audio, start, duration).unwrap(),
            component,
        )
        .unwrap();
    sequence.video_tracks[0]
        .add_clip(Clip::new(asset, start, duration).unwrap())
        .unwrap();
    for (track, field) in [(1, "asset_name"), (2, "file_name")] {
        let mut title = Clip::new_clip_info_title(
            mondrian_core::default_basic_title_font_family(),
            start,
            duration,
        )
        .unwrap();
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::CLIP_INFO_FIELD_PATH.to_owned(),
                value: PropertyValue::Enum(field.to_owned()),
            })
            .unwrap();
        sequence.video_tracks[track].add_clip(title).unwrap();
    }
    sequence.add_video_track();
    let mut metadata = Clip::new_metadata_burn_in_title(
        mondrian_core::default_basic_title_font_family(),
        start,
        duration,
    )
    .unwrap();
    metadata
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: TITLE_METADATA_LINE_PATHS[0].field.into(),
            value: PropertyValue::Enum("media_frame_rate".into()),
        })
        .unwrap();
    let second = TITLE_METADATA_LINE_PATHS[1];
    for (path, value) in [
        (second.enabled, PropertyValue::Bool(true)),
        (second.field, PropertyValue::Enum("sound_timecode".into())),
        (second.track, PropertyValue::Text(audio_track.to_string())),
        (
            TITLE_METADATA_LINE_PATHS[2].enabled,
            PropertyValue::Bool(true),
        ),
        (
            TITLE_METADATA_LINE_PATHS[2].field,
            PropertyValue::Enum("video_codec".into()),
        ),
        (
            TITLE_METADATA_LINE_PATHS[3].enabled,
            PropertyValue::Bool(true),
        ),
        (
            TITLE_METADATA_LINE_PATHS[3].field,
            PropertyValue::Enum("encoded_resolution".into()),
        ),
        (
            TITLE_METADATA_LINE_PATHS[4].enabled,
            PropertyValue::Bool(true),
        ),
        (
            TITLE_METADATA_LINE_PATHS[4].field,
            PropertyValue::Enum("scene".into()),
        ),
    ] {
        metadata
            .apply_property_mutation(PropertyMutation::SetStaticValue { path: path.into(), value })
            .unwrap();
    }
    sequence.video_tracks.last_mut().unwrap().add_clip(metadata).unwrap();

    let mut source = test_media_dependency(path, None, Default::default(), None);
    source.source_asset_name = Some("Library name at submission".to_owned());
    let mut captured = video.clone();
    captured.production.scene = Some("Scene 32".to_owned().try_into().unwrap());
    source.source_video_stream = Some(captured);
    source.source_container = probe.container.clone();
    source.source_resolution = Some(Resolution { width: video.width, height: video.height });
    source.video_stream_index = Some(video.index);
    source.picture = Some(video.picture);
    source.picture_source_extent = Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
        TimelineTimeRange::new(start, duration).unwrap(),
    ));
    let source_map = HashMap::from([(asset, source)]);
    let mut submitted = TimelineExportSnapshot::unprepared(
        mondrian_core::ProjectColorEnvironment::default(),
        sequence,
        vec![],
        source_map,
        TimelineExportRange::EntireSequence,
    );
    let clock = AudioSourceTimecode::from_sample_count(
        172_801_440,
        48_000,
        Some((Rational::FPS_2997, SmpteCountingMode::DropFrame)),
    )
    .unwrap();
    submitted.sound_timecodes.insert(audio, HashMap::from([(component, clock)]));
    let mut queued: TimelineExportSnapshot =
        serde_json::from_slice(&serde_json::to_vec(&submitted).unwrap()).unwrap();
    let mut session = captured_visual_session_for_test(&mut queued);
    let color = queued
        .sequence
        .settings
        .root_program_color_context(&queued.color_environment)
        .unwrap();
    let closure = prepare_export_visual_frame_closure(
        &queued,
        &mut session,
        &ExecutionCancellationToken::new(),
        &queued.sequence,
        FramePosition::new(0, time_base),
        queued.sequence.settings.resolution,
        color,
        TimelineVisualExecutionIntent::Export,
        None,
        None,
    )
    .unwrap();
    let labels = closure.nodes()[0]
        .evaluation()
        .plan()
        .elements
        .iter()
        .flat_map(|element| {
            if let TimelineRenderPlanElement::BasicTitle(title) = element {
                if title.title.positioned_lines.is_empty() {
                    vec![title.title.text.as_str()]
                } else {
                    title.title.positioned_lines.iter().map(|line| line.text.as_str()).collect()
                }
            } else {
                Vec::new()
            }
        })
        .collect::<Vec<_>>();
    let rate = format!("{} fps", video.frame_rate.reduce());
    let encoded = format!("{} x {}", video.width, video.height);
    assert_eq!(
        labels,
        [
            "Library name at submission",
            "camera.mp4",
            &rate,
            "01:00:00;01",
            "H.264",
            &encoded,
            "Scene 32"
        ]
    );
}

#[test]
#[ignore = "real GPU Export decorated Basic Title parity; run independently"]
fn decorated_basic_title_matches_cpu_through_production_export() {
    assert_title_matches_cpu_through_production_export(mondrian_core::BasicTitleContentKind::Text);
}

#[test]
#[ignore = "real GPU Export Timecode Title parity; run independently"]
fn timecode_title_matches_cpu_through_production_export() {
    assert_title_matches_cpu_through_production_export(
        mondrian_core::BasicTitleContentKind::Timecode,
    );
}

#[test]
#[ignore = "real GPU Export Numbers Title parity; run independently"]
fn numbers_title_matches_cpu_through_production_export() {
    assert_title_matches_cpu_through_production_export(
        mondrian_core::BasicTitleContentKind::Numbers,
    );
}

#[test]
#[ignore = "real GPU Export Clip Info Title parity; run independently"]
fn clip_info_title_matches_cpu_through_production_export() {
    assert_title_matches_cpu_through_production_export(
        mondrian_core::BasicTitleContentKind::ClipInfo,
    );
}

#[test]
#[ignore = "real GPU Export metadata burn-in parity; run independently"]
fn metadata_burn_in_matches_cpu_through_production_export() {
    assert_title_matches_cpu_through_production_export(
        mondrian_core::BasicTitleContentKind::MetadataBurnIn,
    );
}

fn assert_title_matches_cpu_through_production_export(
    title_kind: mondrian_core::BasicTitleContentKind,
) {
    use mondrian_core::timeline_data::EditorialSourceIdentity;
    use mondrian_core::{
        AudioSourceComponentId, AudioSourceTimecode, BasicTitle, BasicTitleContentKind, Color,
        SmpteCountingMode, SmpteTimecodeReference, TitleTimecode, TitleTimecodeSource,
        VisualSourceReference,
    };
    use mondrian_effects::{instantiate_effect_node, EffectType};
    use mondrian_timeline::clip::Transform2D;

    let _gpu_visual = GpuVisualExecutionGuard::activate();
    let timecode = title_kind == BasicTitleContentKind::Timecode;
    let raster = Resolution { width: 192, height: 108 };
    let mut child = Sequence::new("Decorated title child");
    child.settings.resolution = raster;
    if timecode {
        child.settings.frame_rate = mondrian_core::Rational::FPS_2997;
    } else if title_kind == BasicTitleContentKind::Numbers {
        child.settings.frame_rate = mondrian_core::Rational::new(48, 1);
    }
    let time_base = child.time_base();
    let font = mondrian_core::default_basic_title_font_family();
    let start = tt(0, time_base);
    let child_frames = if title_kind == BasicTitleContentKind::Numbers {
        4
    } else {
        2
    };
    let duration = tt(child_frames, time_base);
    if title_kind == BasicTitleContentKind::ClipInfo {
        let asset = AssetId::new();
        for (frame, name) in [(0, "A"), (1, "B")] {
            let mut source = Clip::new_solid_color(
                asset,
                Color::TRANSPARENT,
                tt(frame, time_base),
                tt(1, time_base),
            )
            .unwrap();
            source.label = Some(name.to_owned());
            child.video_tracks[1].add_clip(source).unwrap();
        }
    }
    let mut title = if timecode {
        let mut media = Clip::new(AssetId::new(), start, duration).unwrap();
        let media_id = media.id;
        let reference = SmpteTimecodeReference::new(
            child.settings.frame_rate,
            SmpteCountingMode::DropFrame,
            1800,
        )
        .unwrap();
        media.media_interpretation_mut().unwrap().editorial_source =
            Some(EditorialSourceIdentity::new(None, Some(reference), None).unwrap());
        child.video_tracks[1].add_clip(media).unwrap();
        Clip::new_timecode_title(
            TitleTimecode {
                source: TitleTimecodeSource::Media {
                    reference: VisualSourceReference::Clip {
                        clip_id: media_id,
                        retime: Default::default(),
                    },
                },
                position: [20.25, 29.5],
                ..TitleTimecode::default()
            },
            font,
            start,
            duration,
        )
    } else if title_kind == BasicTitleContentKind::Numbers {
        Clip::new_numbers_title(font, start, duration)
    } else if title_kind == BasicTitleContentKind::ClipInfo {
        Clip::new_clip_info_title(font, start, duration)
    } else if title_kind == BasicTitleContentKind::MetadataBurnIn {
        Clip::new_metadata_burn_in_title(font, start, duration)
    } else {
        Clip::new_basic_title("Mondrian\nTitle", font, start, duration)
    }
    .unwrap();
    let mut sound_timecodes = HashMap::new();
    if title_kind == BasicTitleContentKind::MetadataBurnIn {
        let [first, second, ..] = mondrian_core::TITLE_METADATA_LINE_PATHS;
        let asset = AssetId::new();
        let track = child.audio_tracks[0].id;
        let component = AudioSourceComponentId::primary();
        child
            .add_media_audio_clip(track, Clip::new(asset, start, duration).unwrap(), component)
            .unwrap();
        let clock = AudioSourceTimecode::from_sample_count(
            172_801_440,
            48_000,
            Some((Rational::FPS_2997, SmpteCountingMode::DropFrame)),
        )
        .unwrap();
        sound_timecodes.insert(asset, HashMap::from([(component, clock)]));
        for (path, value) in [
            (first.position, PropertyValue::Vec2([0.42, 0.20].into())),
            (second.enabled, PropertyValue::Bool(true)),
            (second.field, PropertyValue::Enum("sound_timecode".into())),
            (second.track, PropertyValue::Text(track.to_string())),
            (second.position, PropertyValue::Vec2([0.52, 0.35].into())),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.to_owned(),
                    value,
                })
                .unwrap();
        }
    }
    if title_kind == BasicTitleContentKind::ClipInfo {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::CLIP_INFO_POSITION_PATH.to_owned(),
                value: PropertyValue::Vec2([0.5, 0.35].into()),
            })
            .unwrap();
    }
    if timecode {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: BasicTitle::TIMECODE_COMPOSITE_ORIGINAL_PATH.to_owned(),
                value: PropertyValue::Bool(false),
            })
            .unwrap();
    }
    for (path, value) in [
        (BasicTitle::FONT_SIZE_PATH, PropertyValue::Float(30.0)),
        (BasicTitle::STROKE_WIDTH_PATH, PropertyValue::Float(3.0)),
        (
            BasicTitle::STROKE_COLOR_PATH,
            PropertyValue::Color(Color::from_rgba8(240, 15, 50, 160)),
        ),
        (BasicTitle::SHADOW_DISTANCE_PATH, PropertyValue::Float(10.0)),
        (BasicTitle::SHADOW_ANGLE_PATH, PropertyValue::Float(211.0)),
        (BasicTitle::SHADOW_SOFTNESS_PATH, PropertyValue::Float(5.0)),
        (
            BasicTitle::SHADOW_COLOR_PATH,
            PropertyValue::Color(Color::from_rgba8(15, 40, 200, 180)),
        ),
        (
            BasicTitle::BACKGROUND_COLOR_PATH,
            PropertyValue::Color(Color::from_rgba8(20, 150, 80, 170)),
        ),
        (
            BasicTitle::BACKGROUND_OPACITY_PATH,
            PropertyValue::Float(0.45),
        ),
        (BasicTitle::OPACITY_PATH, PropertyValue::Float(0.73)),
        (Transform2D::OPACITY_PATH, PropertyValue::Float(0.82)),
    ] {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: path.to_owned(),
                value,
            })
            .unwrap();
    }
    title.transform.set_position([3.5, -2.25].into());
    title.transform.set_scale([0.91, 0.88].into());
    let kind = EffectType::BasicCorrection;
    let mut color = instantiate_effect_node(kind.clone()).unwrap();
    color
        .set_static_value_by_parameter(
            &kind.parameter_id("master_exposure").unwrap(),
            PropertyValue::Float(0.2),
        )
        .unwrap();
    title.add_effect_node(color);
    child.video_tracks[0].add_clip(title).unwrap();

    let mut sequence = Sequence::new("Decorated title export root");
    sequence.settings.resolution = raster;
    sequence.settings.frame_rate = if title_kind == BasicTitleContentKind::Numbers {
        mondrian_core::Rational::FPS_24
    } else {
        child.settings.frame_rate
    };
    let time_base = sequence.time_base();
    let start = tt(0, time_base);
    let duration = tt(2, time_base);
    let mut background =
        Clip::new_solid_color(AssetId::new(), Color::BLACK, start, duration).unwrap();
    let mut ramp = instantiate_effect_node(EffectType::Ramp).unwrap();
    for (key, point) in [("start", [0.0_f32, 0.0]), ("end", [192.0, 0.0])] {
        ramp.set_static_value_by_parameter(
            &EffectType::Ramp.parameter_id(key).unwrap(),
            PropertyValue::Vec2(point.into()),
        )
        .unwrap();
    }
    background.add_effect_node(ramp);
    sequence.video_tracks[0].add_clip(background).unwrap();
    sequence.video_tracks[1]
        .add_clip(Clip::new_nested_sequence(child.id, start, duration, None).unwrap())
        .unwrap();

    let mut timeline = TimelineExportSnapshot {
        sequence,
        sequences: vec![child],
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        sound_timecodes,
        prepared_execution: None,
        range: TimelineExportRange::EntireSequence,
    };
    let mut session = captured_visual_session_for_test(&mut timeline);
    let color = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .unwrap();
    let cancellation = ExecutionCancellationToken::new();
    let render = |session: &mut ExportVisualRenderSession, gpu, frame| {
        session.resource_policy.opportunistic_gpu_acceleration = gpu;
        let mut output = Vec::new();
        let mut context = ExportFrameRenderContext {
            media: &timeline.media,
            color_environment: &timeline.color_environment,
            alpha_mode: ExportAlphaMode::Preserve,
            delivery_pixels: ExportDeliveryPixelContract::unmodified(
                ExportFrameContract::EncodedRgba8Unorm,
            ),
            input_color_counts: None,
            stage_diagnostics: None,
            composite_diagnostics: None,
            export_diagnostics: None,
            visual_session: session,
            cancellation: &cancellation,
        };
        render_sequence_frame_into(
            &timeline,
            &mut context,
            &timeline.sequence,
            frame,
            raster,
            color.clone(),
            SequenceRenderTarget::Deliverable(&mut output),
        )
        .unwrap();
        output
    };
    let frame = i64::from(title_kind != BasicTitleContentKind::Text);
    let cpu = render(&mut session, false, frame);
    if title_kind != BasicTitleContentKind::Text {
        assert_ne!(
            cpu,
            render(&mut session, false, 0),
            "adjacent labels must change the exported pixels"
        );
    }
    assert_eq!(session.visual_diagnostics().gpu_visual_nodes_completed, 0);
    let gpu = render(&mut session, true, frame);
    let diagnostics = session.visual_diagnostics();
    assert_eq!(diagnostics.gpu_visual_nodes_completed, 2);
    assert_eq!(diagnostics.gpu_visual_nested_outputs, 1);
    assert_eq!(diagnostics.gpu_visual_output_readbacks, 1);
    assert_eq!(diagnostics.gpu_visual_spatial_cpu_retries, 0);
    assert_eq!(cpu.len(), (raster.width * raster.height * 4) as usize);
    assert_eq!(gpu.len(), cpu.len());
    assert!(cpu.chunks_exact(4).any(|pixel| pixel[0].abs_diff(pixel[1]) > 8));
    let max_error = cpu.iter().zip(&gpu).map(|(cpu, gpu)| cpu.abs_diff(*gpu)).max().unwrap();
    eprintln!("Title Export ({title_kind:?}) maximum error: {max_error} RGBA8 steps");
    assert!(max_error <= 1);
}
