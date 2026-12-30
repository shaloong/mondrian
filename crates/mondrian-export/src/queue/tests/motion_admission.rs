use super::*;
use mondrian_effects::{
    instantiate_effect_node,
    tracking::{motion::MotionRequest, AnalysisSource},
    EffectType,
};
use mondrian_renderer::{
    clip_motion::{ClipAnalysisCapture, ClipAnalysisInput},
    evaluate_prepared_visual_program, PreparedVisualProgram, TimelineEvaluationRequest,
};
use mondrian_timeline::Clip;

#[test]
fn export_motion_admission_checks_the_original_picture_on_an_identity_frame() {
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rolling.y4m");
    // Chroma siting does not specify the YUV range. Capture goes through the
    // real decoder, which requires an explicit range before conversion.
    let mut bytes = b"YUV4MPEG2 W64 H32 F24:1 Ip A1:1 C420jpeg XCOLORRANGE=LIMITED\n".to_vec();
    for _ in 0..3 {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.extend_from_slice(&[128; 64 * 32 * 3 / 2]);
    }
    std::fs::write(&path, bytes).unwrap();
    let mut dependency = test_media_dependency(
        path.clone(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    let video = mondrian_media::probe_media_info(&path)
        .unwrap()
        .primary_video()
        .unwrap()
        .clone();
    let resolution = Resolution { width: video.width, height: video.height };
    dependency.source_resolution = Some(resolution);
    dependency.picture = Some(video.picture);
    dependency.source_video_stream = Some(video);
    let asset = AssetId::new();
    let media = HashMap::from([(asset, dependency)]);
    let mut sequence = Sequence::new("Replay");
    sequence.settings.frame_rate = mondrian_core::Rational::new(24, 1);
    sequence.settings.color.input.missing_metadata_policy =
        MissingColorMetadataPolicy::AssumeRec709;
    let color = sequence
        .settings
        .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
        .unwrap();
    let mut clip = Clip::new(asset, TimelineTime::ZERO, TimelineTime::new(3, 24).unwrap()).unwrap();
    let route = ExportDecodedSourceRoute::CpuWorking;
    let tone_map = sequence.settings.color.input.auto_tone_map_media;
    let (key, _) = prepare_export_picture_decode(
        &media,
        ExportPictureDecodeSource {
            asset_id: asset,
            source_sample: mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO),
            alpha_interpretation: clip.media_interpretation().unwrap().alpha,
            color_space_override: None,
            auto_tone_map: tone_map,
            pixel_aspect_ratio_override: None,
            field_order_override: None,
            unit: false,
        },
        None,
        &color,
        None,
        route,
    )
    .unwrap();
    let input = ClipAnalysisInput::resolved(
        AnalysisSource {
            asset,
            media: key.source_fingerprint,
            video_stream: key.video_stream_index,
        },
        key.source_contract,
        key.alpha_interpretation,
        &color.media_input(tone_map),
        key.picture_geometry,
    );
    let mut node = instantiate_effect_node(EffectType::RollingShutterRepair).unwrap();
    node.set_static_value_by_parameter(
        &node.effect_type.parameter_id("rate").unwrap(),
        mondrian_core::PropertyValue::Float(0.),
    )
    .unwrap();
    let request = MotionRequest::from_effect(&node).unwrap();
    let capture =
        ClipAnalysisCapture::new(&clip, sequence.settings.frame_rate, input, request).unwrap();
    let record = capture
        .analyze_media(
            &path,
            &mut PreviewDecodeSessionContext::new(),
            &ExecutionCancellationToken::new(),
            |_, _| {},
        )
        .unwrap();
    record.store_in_effect(&mut node).unwrap();
    clip.add_effect_node(node);
    sequence.video_tracks[0].add_clip(clip).unwrap();
    let program = PreparedVisualProgram::prepare(&sequence).unwrap();
    let plan = evaluate_prepared_visual_program(
        &program,
        TimelineEvaluationRequest::export(mondrian_core::FramePosition::new(
            0,
            sequence.time_base(),
        )),
    )
    .unwrap();
    let [TimelineRenderPlanElement::Media(plan)] = plan.elements.as_slice() else {
        panic!("expected media")
    };
    assert!(plan.effect_graph.graph().is_identity());
    assert!(plan.analysis.is_some());
    let admit = |plan: &TimelineMediaPlan| {
        prepare_export_media_decode(
            &media,
            plan,
            Some(Resolution { width: 16, height: 8 }),
            &color,
            None,
            route,
        )
        .map(|(key, _)| key)
    };
    assert_eq!(admit(plan).unwrap().source_resolution, resolution);
    let mut changed = plan.clone();
    changed.auto_tone_map = !changed.auto_tone_map;
    assert!(admit(&changed).is_err_and(|e| e.contains("motion analysis")));
    let mut changed = plan.clone();
    changed.pixel_aspect_ratio_override =
        Some(mondrian_core::timeline_data::PixelAspectRatio::Anamorphic2x);
    assert!(admit(&changed).is_err_and(|e| e.contains("motion analysis")));
}
