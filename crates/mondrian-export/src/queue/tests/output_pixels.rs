use super::*;

#[test]
fn render_timeline_frame_into_clears_canvas_when_no_layers() {
    let mut seq = Sequence::new("empty");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Eight;
    let tb = seq.time_base();
    seq.in_point = Some(tt(0, tb));
    seq.out_point = Some(tt(10, tb));
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = vec![77u8; 4 * 2 * 4];
    render_timeline_frame_into(
        &timeline,
        0,
        4,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        None,
    )
    .expect("render should pass");

    for px in canvas.chunks_exact(4) {
        assert_eq!(px, &[0, 0, 0, 255]);
    }

    let mut alpha_canvas = vec![77u8; 4 * 2 * 4];
    render_timeline_frame_into(
        &timeline,
        0,
        4,
        2,
        ExportAlphaMode::Preserve,
        &mut alpha_canvas,
        None,
        None,
        None,
        None,
    )
    .expect("alpha-preserving empty render should pass");
    assert!(alpha_canvas.chunks_exact(4).all(|pixel| pixel == [0, 0, 0, 0]));
}

#[test]
fn render_timeline_frame_into_preserves_or_flattens_alpha_explicitly() {
    let mut seq = Sequence::new("alpha-delivery");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Eight;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(255, 0, 0, 128),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("alpha solid"),
        )
        .expect("add alpha solid");
    seq.in_point = Some(tt(0, tb));
    seq.out_point = Some(tt(1, tb));
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut preserved = Vec::new();
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::Preserve,
        &mut preserved,
        None,
        None,
        None,
        None,
    )
    .expect("preserve alpha render");
    assert!(preserved.chunks_exact(4).all(|pixel| pixel[3] == 128));

    let mut flattened = Vec::new();
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut flattened,
        None,
        None,
        None,
        None,
    )
    .expect("flatten alpha render");
    assert!(flattened.chunks_exact(4).all(|pixel| pixel[3] == 255));
}

#[test]
fn export_projects_authoring_transform_to_delivery_extents() {
    let projected = project_export_affine(
        [2.0, 0.0, 0.0, 0.0, 2.0, 0.0],
        Resolution { width: 1920, height: 1080 },
        Resolution { width: 1920, height: 1080 },
        Resolution { width: 3840, height: 2160 },
        Resolution { width: 1920, height: 1080 },
        "test media",
    )
    .expect("valid export projection");

    assert_eq!(projected, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
}

#[test]
fn render_timeline_frame_into_uses_rgba64le_canvas_for_ten_bit_no_layers() {
    let mut seq = Sequence::new("empty-ten-bit");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.in_point = Some(tt(0, tb));
    seq.out_point = Some(tt(10, tb));
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = vec![77u8; 4 * 2 * 4];
    render_timeline_frame_into(
        &timeline,
        0,
        4,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        None,
    )
    .expect("render should pass");

    assert_eq!(canvas.len(), 4 * 2 * 8);
    for px in canvas.chunks_exact(8) {
        assert_eq!(px, &[0, 0, 0, 0, 0, 0, 255, 255]);
    }
}

#[test]
fn export_color_stage_diagnostics_for_frame_tracks_output_boundary() {
    let mut seq = Sequence::new("export-stage-diagnostics");
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(32, 96, 160, 255),
                tt(0, tb),
                tt(10, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let _gpu_guard = GpuBoundaryFailureGuard::activate();
    let diagnostics = export_color_stage_diagnostics_for_frame(&timeline, 0, 2, 2)
        .expect("export stage diagnostics");

    assert_eq!(diagnostics.total_stages, 1);
    assert_eq!(diagnostics.cpu_input_stages, 0);
    assert_eq!(diagnostics.cpu_output_stages, 1);
    assert_eq!(diagnostics.gpu_color_stages, 0);
    assert_eq!(diagnostics.upload_stages, 0);
    assert_eq!(diagnostics.readback_stages, 0);
    assert_eq!(diagnostics.gpu_blockers, 0);
    assert_eq!(diagnostics.stage_pixels, 4);
}

#[test]
fn render_timeline_frame_respects_reject_missing_media_color_metadata() {
    let mut seq = Sequence::new("missing-media-color");
    seq.settings.color.input.missing_metadata_policy = MissingColorMetadataPolicy::RejectMedia;
    let tb = seq.time_base();
    let asset_id = AssetId::new();
    seq.video_tracks[0]
        .add_clip(Clip::new(asset_id, tt(0, tb), tt(1, tb)).expect("valid clip"))
        .expect("add clip");

    let temp_path = std::env::temp_dir().join(format!(
        "mondrian-missing-color-{}.mov",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::write(&temp_path, []).expect("create placeholder media path");

    let color_diagnostic = mondrian_media::VideoColorDiagnostic {
        color_range: mondrian_media::DecodedVideoRange::Unknown,
        sampling: None,
        interpretation: mondrian_media::DetectedColorInterpretation {
            candidate_color_space: None,
            confidence: mondrian_media::VideoColorInterpretationConfidence::None,
            source: mondrian_media::VideoColorSpaceSource::MissingMetadata,
            method: mondrian_media::VideoColorDetectionMethod::MissingMetadata,
            evidence: Vec::new(),
            warnings: vec![mondrian_media::VideoColorInterpretationWarning::MissingCicpTags],
            user_overridable: true,
        },
        metadata: Some(mondrian_media::VideoColorMetadata {
            primaries: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
            transfer: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
            matrix: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
        }),
        metadata_hints: Vec::new(),
        hdr_metadata: Vec::new(),
    };
    let mut media = HashMap::new();
    media.insert(
        asset_id,
        test_media_dependency(
            temp_path.clone(),
            None,
            AssetMediaInterpretation::default(),
            Some(color_diagnostic),
        ),
    );
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media,
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = Vec::new();
    let mut counts = InputColorResolutionSourceCounts::default();
    let err = render_timeline_frame_into(
        &timeline,
        0,
        1,
        1,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        Some(&mut counts),
        None,
        None,
        None,
    )
    .expect_err("missing color metadata should be rejected before decode");

    assert!(err.contains("missing color metadata"));
    assert!(err.contains(temp_path.to_string_lossy().as_ref()));
    assert!(err.contains("source=MissingMetadata"));
    assert!(err.contains("primaries=unspecified"));
    assert_eq!(
        counts.count(InputColorResolutionSource::MissingPolicyRejectMedia),
        1
    );
    let _ = std::fs::remove_file(temp_path);
}

#[test]
fn filename_log_suggestion_cannot_change_export_pixels_but_override_does() {
    let root = std::env::temp_dir().join(format!(
        "mondrian-export-filename-color-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("create filename-color root");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/small/h264-bframes.mp4");
    let plain_path = root.join("camera-original.mp4");
    let suggested_path = root.join("camera-S-Log3_S-Gamut3.Cine.mp4");
    std::fs::copy(&fixture, &plain_path).expect("copy plain synthetic source");
    std::fs::copy(&fixture, &suggested_path).expect("copy renamed synthetic source");
    assert_eq!(
        std::fs::read(&plain_path).expect("read plain source"),
        std::fs::read(&suggested_path).expect("read renamed source"),
        "the regression must vary only the file name"
    );

    let missing_metadata = mondrian_media::VideoColorMetadata {
        primaries: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
        transfer: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
        matrix: mondrian_media::VideoColorTag { code: 2, name: None, specified: false },
    };
    let suggestion = mondrian_media::parse_video_color_metadata_hint(
        mondrian_media::VideoColorMetadataHintScope::FileName,
        "filename",
        suggested_path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("UTF-8 test name"),
    )
    .expect("complete camera pair remains visible as a suggestion");
    let plain_interpretation =
        mondrian_media::interpret_video_color_metadata(&missing_metadata, None, &[]);
    let suggested_interpretation = mondrian_media::interpret_video_color_metadata(
        &missing_metadata,
        None,
        std::slice::from_ref(&suggestion),
    );
    assert_eq!(
        suggested_interpretation.candidate_color_space,
        Some(ColorSpace::SonySLog3SGamut3Cine)
    );
    assert_eq!(
        suggested_interpretation.executable_color_space_from_probe(
            Some(mondrian_media::ProvenVideoSampling {
                pixel_format: mondrian_core::PixelFormat::Yuv420p,
                bit_depth: 8,
                has_alpha: false,
            }),
            Some(&missing_metadata),
            std::slice::from_ref(&suggestion),
        ),
        None
    );

    let diagnostic = |interpretation: mondrian_media::DetectedColorInterpretation,
                      hints: Vec<mondrian_media::VideoColorMetadataHint>| {
        mondrian_media::VideoColorDiagnostic {
            color_range: mondrian_media::DecodedVideoRange::Limited,
            sampling: None,
            interpretation,
            metadata: Some(missing_metadata.clone()),
            metadata_hints: hints,
            hdr_metadata: Vec::new(),
        }
    };
    let snapshot = |path: PathBuf,
                    color_diagnostic: mondrian_media::VideoColorDiagnostic,
                    override_color_space: Option<ColorSpace>| {
        let mut sequence = Sequence::new("filename color authority");
        let time_base = sequence.time_base();
        let asset_id = AssetId::new();
        let mut clip =
            Clip::new(asset_id, tt(0, time_base), tt(10, time_base)).expect("valid media clip");
        clip.media_interpretation_mut()
            .expect("media interpretation")
            .color_space_override = override_color_space;
        sequence.video_tracks[0].add_clip(clip).expect("add media clip");
        sequence.in_point = Some(tt(0, time_base));
        sequence.out_point = Some(tt(10, time_base));
        let mut dependency = test_media_dependency(
            path,
            None,
            AssetMediaInterpretation::default(),
            Some(color_diagnostic),
        );
        dependency.source_resolution = Some(Resolution { width: 64, height: 64 });
        TimelineExportSnapshot {
            sound_timecodes: Default::default(),
            sequence,
            sequences: Vec::new(),
            media: HashMap::from([(asset_id, dependency)]),
            color_environment: mondrian_core::ProjectColorEnvironment::default(),
            prepared_execution: None,
            range: TimelineExportRange::SequenceInOut,
        }
    };

    let plain = snapshot(
        plain_path,
        diagnostic(plain_interpretation, Vec::new()),
        None,
    );
    let suggested = snapshot(
        suggested_path.clone(),
        diagnostic(suggested_interpretation.clone(), vec![suggestion.clone()]),
        None,
    );
    let overridden = snapshot(
        suggested_path,
        diagnostic(suggested_interpretation, vec![suggestion]),
        Some(ColorSpace::SonySLog3SGamut3Cine),
    );
    let render = |timeline: &TimelineExportSnapshot| {
        let mut canvas = Vec::new();
        let mut counts = InputColorResolutionSourceCounts::default();
        render_timeline_frame_into(
            timeline,
            0,
            16,
            16,
            ExportAlphaMode::FlattenBlack,
            &mut canvas,
            Some(&mut counts),
            None,
            None,
            None,
        )
        .expect("render synthetic source");
        (canvas, counts)
    };

    let (plain_pixels, plain_counts) = render(&plain);
    let (suggested_pixels, suggested_counts) = render(&suggested);
    let (override_pixels, override_counts) = render(&overridden);
    assert_eq!(plain_pixels, suggested_pixels);
    assert_eq!(plain_counts, suggested_counts);
    assert_eq!(
        plain_counts.count(InputColorResolutionSource::MissingPolicyAssumeRec709),
        1
    );
    assert_ne!(override_pixels, plain_pixels);
    assert_eq!(
        override_counts.count(InputColorResolutionSource::Override),
        1
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn shared_compositor_applies_media_effects_for_export() {
    let mut scratch = mondrian_renderer::TimelineCompositeScratch::default();
    let media = test_working_frame(&[120, 80, 40, 255], 1, 1);
    let output = mondrian_renderer::composite_timeline_elements(
        1,
        1,
        &[mondrian_renderer::TimelineCompositeElement::Media(
            mondrian_renderer::TimelineMediaLayer {
                frame: &media,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_graph: compile_reference_effect_graph(&EffectRenderPlan {
                    ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                        exposure: 0.0,
                        contrast: 1.0,
                        saturation: 0.0,
                        working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                    }],
                })
                .expect("compile media effect graph"),
                frame_seed: 0,

                processor_input_plan: None,
            },
        )],
        mondrian_renderer::TimelineCompositeOptions::default(),
        &mut scratch,
    )
    .expect("composite export media effect");

    assert_eq!(output[0], output[1]);
    assert_eq!(output[1], output[2]);
    assert_eq!(output[3], 255);
}

#[test]
fn shared_compositor_respects_adjustment_order_for_export() {
    let mut scratch = mondrian_renderer::TimelineCompositeScratch::default();
    let lower = test_working_frame(&[255, 0, 0, 255, 255, 0, 0, 255], 2, 1);
    let upper = test_working_frame(&[0, 0, 0, 0, 0, 255, 0, 255], 2, 1);
    let output = mondrian_renderer::composite_timeline_elements(
        2,
        1,
        &[
            mondrian_renderer::TimelineCompositeElement::Media(
                mondrian_renderer::TimelineMediaLayer {
                    frame: &lower,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                    effect_graph: compile_reference_effect_graph(&EffectRenderPlan::default())
                        .expect("compile identity graph"),
                    frame_seed: 0,

                    processor_input_plan: None,
                },
            ),
            mondrian_renderer::TimelineCompositeElement::Adjustment(
                mondrian_renderer::TimelineAdjustmentLayer {
                    processor_input_plan: None,
                    effect_graph: compile_reference_effect_graph(&EffectRenderPlan {
                        ops: vec![mondrian_effects::EffectRenderOp::ColorAdjust {
                            exposure: 0.0,
                            contrast: 1.0,
                            saturation: 0.0,
                            working_color_space: test_working_color_space(),
                        }],
                    })
                    .expect("compile adjustment graph"),
                    opacity: 1.0,
                    blend_policy: mondrian_effects::EffectPassBlendPolicy::Blend(BlendMode::Normal),
                    frame_seed: 0,
                },
            ),
            mondrian_renderer::TimelineCompositeElement::Media(
                mondrian_renderer::TimelineMediaLayer {
                    frame: &upper,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                    effect_graph: compile_reference_effect_graph(&EffectRenderPlan::default())
                        .expect("compile identity graph"),
                    frame_seed: 0,

                    processor_input_plan: None,
                },
            ),
        ],
        mondrian_renderer::TimelineCompositeOptions::default(),
        &mut scratch,
    )
    .expect("composite export adjustment stack");

    assert_eq!(output[0], output[1]);
    assert_eq!(output[1], output[2]);
    assert!(output[0] > 0);
    assert_eq!(output[3], 255);
    assert!(output[5] > output[4]);
    assert!(output[5] > output[6]);
    assert_eq!(output[7], 255);
}

#[test]
fn ten_bit_cpu_float_fallback_does_not_record_precision_failure() {
    let mut seq = Sequence::new("high-bit-float-fallback");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(128, 128, 128, 255),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut export_diagnostics = ExportJobColorDiagnostics::default();
    let mut canvas = vec![0u8; 2 * 2 * 8];
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        Some(&mut export_diagnostics),
    )
    .expect("render high-bit should pass");

    assert_eq!(canvas.len(), 2 * 2 * 8);
    assert_eq!(
        export_diagnostics.output_precision_failures, 0,
        "high-bit float path should not record precision failure"
    );
    assert_eq!(
        export_diagnostics.output_precision_failure_reasons.total(),
        0,
        "high-bit float path should have zero precision failure reasons"
    );
}

#[test]
fn ten_bit_cpu_fallback_produces_correct_rgba64le_canvas() {
    let mut seq = Sequence::new("high-bit-canvas-check");
    seq.settings.delivery.bit_depth = DeliveryBitDepth::Ten;
    let tb = seq.time_base();
    seq.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color::from_rgba8(200, 100, 50, 255),
                tt(0, tb),
                tt(1, tb),
            )
            .expect("valid clip"),
        )
        .expect("add solid clip");
    let timeline = TimelineExportSnapshot {
        sound_timecodes: Default::default(),
        sequence: seq,
        sequences: Vec::new(),
        media: HashMap::new(),
        color_environment: mondrian_core::ProjectColorEnvironment::default(),
        prepared_execution: None,
        range: TimelineExportRange::SequenceInOut,
    };

    let mut canvas = vec![0u8; 2 * 2 * 8];
    render_timeline_frame_into(
        &timeline,
        0,
        2,
        2,
        ExportAlphaMode::FlattenBlack,
        &mut canvas,
        None,
        None,
        None,
        None,
    )
    .expect("render high-bit canvas");

    assert_eq!(canvas.len(), 2 * 2 * 8);
    for px in canvas.chunks_exact(8) {
        let r = u16::from_le_bytes([px[0], px[1]]);
        let g = u16::from_le_bytes([px[2], px[3]]);
        let b = u16::from_le_bytes([px[4], px[5]]);
        let a = u16::from_le_bytes([px[6], px[7]]);
        assert!(r > 0, "R channel should be nonzero in rgba64le");
        assert!(g > 0, "G channel should be nonzero in rgba64le");
        assert!(b > 0, "B channel should be nonzero in rgba64le");
        assert_eq!(a, u16::MAX, "alpha should be 1.0 in rgba64le");
    }
}
