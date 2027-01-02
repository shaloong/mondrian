use super::*;
use mondrian_core::{Color, ColorFrameAlpha, Rational, TimelineTimeRange};
use mondrian_effects::*;
use mondrian_timeline::{Track, VideoTransition, VideoTransitionType};
use std::{
    num::NonZeroU16,
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Debug)]
struct NamedFactory {
    time: TimelineTime,
    calls: Arc<AtomicUsize>,
    metadata: bool,
}

#[derive(Debug)]
struct PrefixFactory(Arc<AtomicUsize>, bool);

impl EffectFloatProcessorFactory for PrefixFactory {
    fn alpha_contract(&self) -> EffectAlphaContract {
        if self.1 {
            EffectAlphaContract::NATIVE_FLOAT
        } else {
            EffectAlphaContract::IDENTITY
        }
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(0, 0)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        Ok(Box::new(Self(self.0.clone(), self.1)))
    }
}

impl EffectFloatProcessorInstance for PrefixFactory {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        control.check()?;
        self.0.fetch_add(1, Ordering::SeqCst);
        let alpha = if self.1 {
            ColorFrameAlpha::PremultipliedFloat
        } else {
            ColorFrameAlpha::StraightCoverage
        };
        let pixels = vec![[2.0, -0.5, 1.0, if self.1 { 0.0 } else { 1.0 }]; frame.pixels().len()];
        *frame = EffectFloatFrame::from_pixels(
            frame.extent(),
            frame.format().with_alpha(alpha),
            frame.sampling(),
            pixels,
        )
        .unwrap();
        Ok(None)
    }
}

impl EffectFloatProcessorFactory for NamedFactory {
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        EffectProcessorOccurrenceKind::VideoTransition
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(NonZeroU16::new(2).unwrap())
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::NATIVE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(0, 0)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        control: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        control.check()?;
        Ok(Box::new(Self {
            time: self.time,
            calls: self.calls.clone(),
            metadata: self.metadata,
        }))
    }
}

fn failure(error: EffectTemporalExecutionError) -> EffectProcessorInvocationError {
    EffectProcessorInvocationError::InputFailed(Box::new(EffectExecutionError::TemporalInput {
        source: Box::new(error),
    }))
}

impl EffectFloatProcessorInstance for NamedFactory {
    fn process(
        &mut self,
        frame: &mut EffectFloatFrame,
        params: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        resources: &mut EffectProcessorResources<'_>,
    ) -> Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let request = EffectProcessorInputRequest {
            time: self.time,
            frame_extent: frame.extent(),
            sampling: frame.sampling(),
            // Producer representation must remain independent of this staging.
            format: frame.format().with_alpha(ColorFrameAlpha::StraightFloat),
            region: if self.metadata {
                EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] }
            } else {
                EffectProcessorInputRegion::FullFrame
            },
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let (left, origin) = resources
            .resolve_named_input_f32(0, request, 0, control)
            .map_err(failure)?
            .into_image()
            .expect("complete lower stack and endpoint");
        assert_eq!(origin, [0, 0]);
        assert_eq!(left.format().alpha(), ColorFrameAlpha::PremultipliedFloat);
        assert!(
            control.resolves_named_processor_inputs(),
            "original source loan restored"
        );
        let (right, _) = resources
            .resolve_named_input_f32(1, request, left.retained_bytes(), control)
            .map_err(failure)?
            .into_image()
            .expect("complete second endpoint");
        assert_eq!(right.format(), left.format());
        if self.metadata {
            assert!(left.pixels().is_empty() && right.pixels().is_empty());
            assert!(left.roi().is_empty() && right.roi().is_empty());
            return Ok(None);
        }
        let progress = params["progress"].as_f64().unwrap() as f32;
        let pixels = left
            .pixels()
            .iter()
            .zip(right.pixels())
            .map(|(a, b)| std::array::from_fn(|i| a[i] * (1.0 - progress) + b[i] * progress))
            .collect();
        *frame =
            EffectFloatFrame::from_pixels(frame.extent(), left.format(), frame.sampling(), pixels)
                .unwrap();
        Ok(None)
    }
}

fn render(
    timeline: &TimelineExportSnapshot,
    frame: i64,
    budget: Option<usize>,
    cancellation: &ExecutionCancellationToken,
) -> Result<CpuColorFrame, String> {
    let mut policy = service::ExportExecutionResourcePolicy::default();
    if let Some(budget) = budget {
        policy.effect_working_bytes = budget;
    }
    // An owned protocol fixture, intentionally below closed Product admission.
    let mut session = if timeline.prepared_execution.is_some() {
        ExportVisualRenderSession::for_timeline(907, policy, timeline)?
    } else {
        ExportVisualRenderSession::for_reference_generation(907, policy)
    };
    let color = timeline
        .sequence
        .settings
        .root_program_color_context(&timeline.color_environment)
        .map_err(|e| e.to_string())?;
    let mut output = None;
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
        visual_session: &mut session,
        cancellation,
    };
    let result = render_sequence_frame_into(
        timeline,
        &mut context,
        &timeline.sequence,
        frame,
        timeline.sequence.settings.resolution,
        color,
        SequenceRenderTarget::Working(&mut output),
    );
    session.release_decode_sessions()?;
    result?;
    output.ok_or_else(|| "no working export frame".into())
}

fn fixture(
    time: TimelineTime,
    metadata: bool,
    missing: bool,
    emission: bool,
) -> (
    tempfile::TempDir,
    TimelineExportSnapshot,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("named-history.y4m");
    let resolution = Resolution { width: 4, height: 2 };
    let mut data = b"YUV4MPEG2 W4 H2 F1:1 Ip A1:1 C444\n".to_vec();
    for [y, u, v] in [[76u8, 84, 255], [29, 255, 107], [150, 44, 21]] {
        data.extend_from_slice(b"FRAME\n");
        for component in [y, u, v] {
            data.extend(std::iter::repeat_n(component, 8));
        }
    }
    std::fs::write(&path, data).unwrap();
    let mut dependency = test_media_dependency(
        path.clone(),
        None,
        AssetMediaInterpretation {
            range: mondrian_core::timeline_data::MediaRangeInterpretation::Override {
                range: mondrian_core::timeline_data::MediaSignalRange::Full,
            },
            ..Default::default()
        },
        None,
    );
    let stream = mondrian_media::probe_media_info(&path).unwrap().video_streams[0].clone();
    dependency.video_stream_index = Some(stream.index);
    dependency.picture = Some(stream.picture);
    dependency.color_diagnostic = Some(mondrian_media::VideoColorDiagnostic::from_stream(&stream));
    dependency.source_video_stream = Some(stream);
    dependency.source_resolution = Some(resolution);
    dependency.picture_source_extent = Some(mondrian_timeline::PictureSourceExtent::TimelineRange(
        TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(3, 1).unwrap()).unwrap(),
    ));
    let asset = AssetId::new();
    let mut sequence = Sequence::new("actual named Export sources");
    sequence.settings.frame_rate = Rational::new(4, 1);
    sequence.settings.resolution = resolution;
    sequence.settings.color.input.missing_metadata_policy =
        MissingColorMetadataPolicy::AssumeRec709;
    sequence.video_tracks.clear();
    let processor_contract = EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        ..EffectExecutionContract::IDENTITY
    };
    let prefix_calls = Arc::new(AtomicUsize::new(0));
    let prefix_key = format!("test.export.named-prefix.{}", AssetId::new());
    let count = prefix_calls.clone();
    register_effect_definition(
        EffectDefinition::new(
            &prefix_key,
            "associated prefix",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(processor_contract)
        .with_custom_float_processor_factory(
            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
            None,
            EffectCachePolicy::Uncacheable,
            Arc::new(PrefixFactory(count, emission)),
        ),
    )
    .unwrap();
    let mut lower = Track::new_video("original lower stack");
    let mut base = Clip::new_solid_color(
        AssetId::new(),
        Color::WHITE,
        TimelineTime::ZERO,
        TimelineTime::new(4, 1).unwrap(),
    )
    .unwrap();
    base.add_effect_node(EffectNode::new(EffectType::External(prefix_key)));
    lower.add_clip(base).unwrap();
    sequence.video_tracks.push(lower);
    let mut track = Track::new_video("original endpoints");
    let mut left = Clip::new(asset, TimelineTime::ZERO, TimelineTime::new(2, 1).unwrap()).unwrap();
    let mut right = Clip::new_solid_color(
        AssetId::new(),
        Color { r: -1.0, g: 3.0, b: 0.25, a: 1.0 },
        TimelineTime::new(2, 1).unwrap(),
        TimelineTime::new(2, 1).unwrap(),
    )
    .unwrap();
    for (clip, opacity) in [(&mut left, 0.5), (&mut right, 0.25)] {
        clip.apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            value: mondrian_core::PropertyValue::Float(opacity),
        })
        .unwrap();
    }
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        TimelineTimeRange::new(
            TimelineTime::new(3, 2).unwrap(),
            TimelineTime::new(1, 1).unwrap(),
        )
        .unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let key = format!("test.export.named-reader.{}", AssetId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "owned named reader",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(processor_contract)
        .with_video_transition_processor_factory(
            Arc::new(move |_, context| {
                // Reference pixels belong to this exact requested time.
                let elapsed = time.checked_sub(TimelineTime::new(3, 2).unwrap()).unwrap();
                let progress = elapsed.to_f64();
                assert!(context.progress.normalized_f64().is_some());
                Ok(serde_json::json!({"progress": progress}))
            }),
            Arc::new(NamedFactory { time, calls: calls.clone(), metadata }),
            256,
        ),
    )
    .unwrap();
    let author = instantiate_video_transition_definition(&key, None).unwrap();
    let mondrian_core::timeline_data::FlatVideoTransitionDefinition::External { definition_id } =
        author.definition
    else {
        panic!("external fixture")
    };
    transition.transition_type = VideoTransitionType::External { definition_id };
    transition.params = author.params;
    transition.properties = author.properties;
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    sequence.video_tracks.push(track);
    sequence.video_transitions.push(transition);
    if missing {
        std::fs::remove_file(&path).unwrap();
    }
    (
        dir,
        TimelineExportSnapshot {
            sound_timecodes: Default::default(),
            sequence,
            sequences: Vec::new(),
            media: HashMap::from([(asset, dependency)]),
            color_environment: Default::default(),
            prepared_execution: None,
            range: TimelineExportRange::EntireSequence,
        },
        calls,
        prefix_calls,
    )
}

#[test]
fn export_named_real_media_and_historical_shared_prefix_match_original_compositor() {
    for (requested_frame, emission) in [(7, false), (8, false), (7, true), (8, true)] {
        let time = TimelineTime::new(requested_frame, 4).unwrap();
        let (_dir, timeline, calls, prefix) = fixture(time, false, false, emission);
        let mut reference = timeline.clone();
        reference.sequence.video_transitions[0].transition_type =
            VideoTransitionType::CrossDissolve;
        let expected = render(
            &reference,
            requested_frame,
            None,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
        let before = prefix.load(Ordering::SeqCst);
        let actual = render(&timeline, 8, None, &ExecutionCancellationToken::new()).unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one waiting invocation, no replay"
        );
        assert_eq!(
            prefix.load(Ordering::SeqCst) - before,
            if requested_frame == 8 { 1 } else { 2 },
            "one original current prefix and at most one historical shared prefix"
        );
        let alpha = ColorFrameAlpha::PremultipliedFloat;
        for (a, b) in actual.rgba_f32().data.iter().zip(&expected.rgba_f32().data) {
            let a = convert_alpha_sample(*a, actual.descriptor().alpha, alpha).unwrap();
            let b = convert_alpha_sample(*b, expected.descriptor().alpha, alpha).unwrap();
            for (a, b) in a.into_iter().zip(b) {
                assert!((a - b).abs() < 1e-5, "{a} != {b}");
            }
        }
    }
}

#[test]
fn export_named_metadata_does_not_fetch_missing_raw_media_or_historical_pixels() {
    let (_dir, timeline, calls, prefix) =
        fixture(TimelineTime::new(7, 4).unwrap(), true, true, false);
    render(&timeline, 8, None, &ExecutionCancellationToken::new()).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        prefix.load(Ordering::SeqCst),
        1,
        "metadata must not execute a historical prefix"
    );
}

#[test]
fn export_named_source_error_and_budget_refusal_do_not_replay_or_run_historical_dsp() {
    for missing in [false, true] {
        let (_dir, timeline, calls, prefix) =
            fixture(TimelineTime::new(7, 4).unwrap(), false, missing, false);
        let result = render(
            &timeline,
            8,
            (!missing).then_some(1),
            &ExecutionCancellationToken::new(),
        );
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(missing),
            "a missing source must fail inside the real named call; the tiny budget refuses before DSP");
        assert_eq!(
            prefix.load(Ordering::SeqCst),
            usize::from(missing),
            "only the original current prefix may execute before source failure"
        );
    }
    let (_dir, timeline, calls, prefix) =
        fixture(TimelineTime::new(7, 4).unwrap(), false, false, false);
    let canceled = ExecutionCancellationToken::new();
    canceled.cancel();
    assert!(render(&timeline, 8, None, &canceled).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(prefix.load(Ordering::SeqCst), 0);
}

fn replace_left_with_title(timeline: &mut TimelineExportSnapshot) {
    use mondrian_core::{BasicTitle, PropertyMutation, PropertyValue};
    timeline.sequence.settings.resolution = Resolution { width: 317, height: 179 };
    let left = &mut timeline.sequence.video_tracks[1].clips[0];
    let mut title = Clip::new_basic_title(
        "Named crop",
        mondrian_core::default_basic_title_font_family(),
        left.position,
        left.duration,
    )
    .unwrap();
    title.id = left.id;
    for (path, value) in [
        (BasicTitle::FONT_SIZE_PATH, PropertyValue::Float(28.0)),
        (
            BasicTitle::FILL_PATH,
            PropertyValue::Color(Color { r: 2.0, g: -0.25, b: 1.5, a: 0.6 }),
        ),
        (
            mondrian_timeline::clip::Transform2D::OPACITY_PATH,
            PropertyValue::Float(0.5),
        ),
    ] {
        title
            .apply_property_mutation(PropertyMutation::SetStaticValue { path: path.into(), value })
            .unwrap();
    }
    for (time, size) in [
        (TimelineTime::ZERO, 20.0),
        (TimelineTime::new(2, 1).unwrap(), 44.0),
    ] {
        title
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: BasicTitle::FONT_SIZE_PATH.into(),
                keyframe: mondrian_core::Keyframe::linear(time, PropertyValue::Float(size)),
            })
            .unwrap();
    }
    *left = title;
}

#[test]
fn export_named_title_history_preserves_original_crop_pixels_and_frozen_fonts() {
    assert_export_named_title_history(false, false);
}

#[test]
fn export_named_temporal_title_matches_ordinary_pixels_without_double_processing() {
    assert_export_named_title_history(true, false);
}

#[test]
fn export_named_temporal_title_child_matches_original_runtime_source() {
    assert_export_named_title_history(true, true);
}

fn assert_export_named_title_history(temporal: bool, nested: bool) {
    for requested_frame in [7, 8] {
        let time = TimelineTime::new(requested_frame, 4).unwrap();
        let (_dir, mut timeline, calls, prefix) = fixture(time, false, false, false);
        replace_left_with_title(&mut timeline);
        if temporal {
            let kind =
                EffectType::External(format!("test.export.title-history.{}", AssetId::new()));
            let past = TimelineTime::new(3, 8).unwrap();
            register_effect_definition(
                EffectDefinition::new(
                    kind.key(),
                    "Exact title history",
                    Default::default(),
                    EffectColorDomainContract::SCENE_LINEAR,
                )
                .with_execution_contract(EffectExecutionContract {
                    execution_modes: EffectExecutionModes::CPU_F32,
                    temporal_input: EffectTemporalInputExtent {
                        past: EffectTemporalSpan::Finite(past),
                        future: EffectTemporalSpan::None,
                    },
                    roi_propagation: EffectRoiPropagation::PixelLocal,
                    ..EffectExecutionContract::IDENTITY
                })
                .with_graph_builder(Arc::new(move |_, _, graph| {
                    graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                        sample_offset: TimelineTime::ZERO.checked_sub(past).unwrap(),
                        mix: 0.25,
                    });
                    Ok(())
                })),
            )
            .unwrap();
            timeline.sequence.video_tracks[1].clips[0].add_effect_node(EffectNode::new(kind));
        }
        if nested {
            let mut child = Sequence::new("Original title source child");
            child.settings = timeline.sequence.settings.clone();
            let mut clip = timeline.sequence.video_tracks[1].clips[0].clone();
            clip.id = mondrian_core::ClipId::new();
            // The left transition endpoint requests t=2s beyond its Clip end.
            // The child needs an actual source handle there; a child ending at
            // exactly 2s correctly evaluates to an empty Timeline.
            clip.duration = TimelineTime::new(3, 1).unwrap();
            child.video_tracks[0].add_clip(clip).unwrap();
            replace_left_with_child(&mut timeline, child);
        }
        refresh_test_execution_snapshot(&mut timeline, false);
        let mut reference = timeline.clone();
        reference.sequence.video_transitions[0].transition_type =
            VideoTransitionType::CrossDissolve;
        refresh_test_execution_snapshot(&mut reference, false);
        let expected = render(
            &reference,
            requested_frame,
            None,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
        assert!(
            expected.rgba_f32().data.iter().any(|p| p != &expected.rgba_f32().data[0]),
            "original title must contribute visible cropped glyphs at frame {requested_frame}"
        );
        let before = prefix.load(Ordering::SeqCst);
        let actual = render(&timeline, 8, None, &ExecutionCancellationToken::new()).unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "original named invocation is not replayed"
        );
        assert_eq!(
            prefix.load(Ordering::SeqCst) - before,
            if requested_frame == 8 { 1 } else { 2 }
        );
        assert_eq!(actual.rgba_f32().data.len(), expected.rgba_f32().data.len());
        for (a, b) in actual.rgba_f32().data.iter().zip(&expected.rgba_f32().data) {
            let a = convert_alpha_sample(
                *a,
                actual.descriptor().alpha,
                ColorFrameAlpha::PremultipliedFloat,
            )
            .unwrap();
            let b = convert_alpha_sample(
                *b,
                expected.descriptor().alpha,
                ColorFrameAlpha::PremultipliedFloat,
            )
            .unwrap();
            for (a, b) in a.into_iter().zip(b) {
                assert!(
                    (a - b).abs() < 1e-5,
                    "title placement/working pixels differ: {a} != {b}"
                );
            }
        }
    }
}

fn assert_working_pixels_match(actual: &CpuColorFrame, expected: &CpuColorFrame) {
    assert_eq!(actual.rgba_f32().data.len(), expected.rgba_f32().data.len());
    for (a, b) in actual.rgba_f32().data.iter().zip(&expected.rgba_f32().data) {
        let actual = convert_alpha_sample(
            *a,
            actual.descriptor().alpha,
            ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        let expected = convert_alpha_sample(
            *b,
            expected.descriptor().alpha,
            ColorFrameAlpha::PremultipliedFloat,
        )
        .unwrap();
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 1e-5,
                "child working pixels differ: {actual} != {expected}"
            );
        }
    }
}

fn replace_left_with_child(timeline: &mut TimelineExportSnapshot, child: Sequence) {
    let left = &mut timeline.sequence.video_tracks[1].clips[0];
    let mut nested =
        Clip::new_nested_sequence(child.id, left.position, left.duration, None).unwrap();
    nested.id = left.id;
    nested
        .apply_property_mutation(mondrian_core::PropertyMutation::SetStaticValue {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            value: mondrian_core::PropertyValue::Float(0.5),
        })
        .unwrap();
    *left = nested;
    timeline.sequences.push(child);
}

#[test]
fn export_named_child_history_matches_original_nested_composition_without_replay() {
    for requested_frame in [7, 8] {
        let time = TimelineTime::new(requested_frame, 4).unwrap();
        let (_dir, mut timeline, calls, prefix) = fixture(time, false, false, false);
        let mut child = Sequence::new("original named child");
        child.settings.frame_rate = Rational::new(3, 1);
        child.settings.resolution = Resolution { width: 3, height: 1 };
        for (position, color) in [
            (
                TimelineTime::ZERO,
                Color { r: 1.75, g: -0.5, b: 0.25, a: 0.6 },
            ),
            (
                TimelineTime::new(2, 1).unwrap(),
                Color { r: -0.25, g: 0.5, b: 2.5, a: 0.8 },
            ),
        ] {
            child.video_tracks[0]
                .add_clip(
                    Clip::new_solid_color(
                        AssetId::new(),
                        color,
                        position,
                        TimelineTime::new(2, 1).unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        replace_left_with_child(&mut timeline, child);
        refresh_test_execution_snapshot(&mut timeline, false);
        let mut reference = timeline.clone();
        reference.sequence.video_transitions[0].transition_type =
            VideoTransitionType::CrossDissolve;
        refresh_test_execution_snapshot(&mut reference, false);
        let expected = render(
            &reference,
            requested_frame,
            None,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
        let before = prefix.load(Ordering::SeqCst);
        let actual = render(&timeline, 8, None, &ExecutionCancellationToken::new())
            .expect("original child source must run on the waiting invocation's bank");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "original named DSP must not replay"
        );
        assert_eq!(
            prefix.load(Ordering::SeqCst) - before,
            if requested_frame == 8 { 1 } else { 2 },
            "historical background is shared by both ports"
        );
        assert_working_pixels_match(&actual, &expected);
    }
}

#[test]
fn export_named_temporal_child_matches_ordinary_batch_pixels_without_replay() {
    assert_export_named_temporal_child(None);
}

#[test]
fn export_named_temporal_nested_child_matches_original_samples_without_replay() {
    assert_export_named_temporal_child(Some((
        Resolution { width: 3, height: 1 },
        mondrian_core::timeline_data::PixelAspectRatio::Square,
    )));
}

#[test]
fn export_named_temporal_nested_child_preserves_child_raster_and_sampling() {
    assert_export_named_temporal_child(Some((
        Resolution { width: 5, height: 2 },
        mondrian_core::timeline_data::PixelAspectRatio::D1DvNtscWidescreen,
    )));
}

fn assert_export_named_temporal_child(
    nested: Option<(Resolution, mondrian_core::timeline_data::PixelAspectRatio)>,
) {
    for requested_frame in [7, 8] {
        let (_dir, mut timeline, calls, prefix) = fixture(
            TimelineTime::new(requested_frame, 4).unwrap(),
            false,
            false,
            false,
        );
        let asset = timeline.sequence.video_tracks[1].clips[0].media_asset_id().unwrap();
        let mut child = Sequence::new("Original temporal Media child");
        child.settings.frame_rate = Rational::new(3, 1);
        child.settings.resolution = Resolution { width: 3, height: 1 };
        child.settings.color = timeline.sequence.settings.color.clone();
        let media = Clip::new(asset, TimelineTime::ZERO, TimelineTime::new(2, 1).unwrap()).unwrap();
        let offset = TimelineTime::new(1, 2).unwrap();
        let kind = EffectType::External(format!("test.export.temporal-child.{}", AssetId::new()));
        register_effect_definition(
            EffectDefinition::new(
                kind.key(),
                "Finite temporal child",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::None,
                    future: EffectTemporalSpan::Finite(offset),
                },
                roi_propagation: EffectRoiPropagation::PixelLocal,
                ..EffectExecutionContract::IDENTITY
            })
            .with_graph_builder(Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: offset,
                    mix: 0.25,
                });
                Ok(())
            })),
        )
        .unwrap();
        let mut media = if let Some((resolution, par)) = nested {
            let mut sampled = Sequence::new("Original sampled temporal child");
            sampled.settings.frame_rate = Rational::new(5, 1);
            sampled.settings.resolution = resolution;
            sampled.settings.pixel_aspect_ratio = par;
            sampled.settings.color = child.settings.color.clone();
            let clip = Clip::new_nested_sequence(sampled.id, media.position, media.duration, None)
                .unwrap();
            sampled.video_tracks[0].add_clip(media).unwrap();
            timeline.sequences.push(sampled);
            clip
        } else {
            media
        };
        media.add_effect_node(EffectNode::new(kind));
        child.video_tracks[0].add_clip(media).unwrap();
        let child_id = child.id;
        replace_left_with_child(&mut timeline, child);
        // Both requested parent instants select child frame2/3. Its +1/2
        // source is7/6, a distinct decoded frame in the lossless fixture.
        timeline.sequence.video_tracks[1].clips[0]
            .set_constant_source_time_map(
                TimelineTime::new(-13, 12).unwrap(),
                mondrian_core::TimeScale::new(1, 1).unwrap(),
            )
            .unwrap();
        refresh_test_execution_snapshot(&mut timeline, false);
        let mut reference = timeline.clone();
        reference.sequence.video_transitions[0].transition_type =
            VideoTransitionType::CrossDissolve;
        refresh_test_execution_snapshot(&mut reference, false);
        let expected = render(
            &reference,
            requested_frame,
            None,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
        let mut without_temporal = reference.clone();
        let plain_clip = &mut without_temporal
            .sequences
            .iter_mut()
            .find(|child| child.id == child_id)
            .unwrap()
            .video_tracks[0]
            .clips[0];
        let effect_id = plain_clip.effects[0].id;
        plain_clip.remove_effect(effect_id).unwrap();
        refresh_test_execution_snapshot(&mut without_temporal, false);
        let plain = render(
            &without_temporal,
            requested_frame,
            None,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
        assert_ne!(
            expected.rgba_f32().data,
            plain.rgba_f32().data,
            "the temporal graph must change real output"
        );
        let before = prefix.load(Ordering::SeqCst);
        let actual = render(&timeline, 8, None, &ExecutionCancellationToken::new())
            .expect("original runtime child must consume every temporal batch");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            prefix.load(Ordering::SeqCst) - before,
            if requested_frame == 8 { 1 } else { 2 }
        );
        assert_working_pixels_match(&actual, &expected);
    }
}

#[test]
fn export_named_child_reentry_keeps_original_program_color_and_single_execution() {
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
    ] {
        let (_dir, mut timeline, calls, prefix) =
            fixture(TimelineTime::new(7, 4).unwrap(), false, false, false);
        timeline.color_environment =
            mondrian_core::ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
            });
        timeline.sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
        // The parent selects 7/4 on the declared 3fps child grid: frame 5.
        let (_child_dir, mut child, child_calls, child_prefix) =
            fixture(TimelineTime::new(5, 3).unwrap(), false, false, false);
        child.sequence.settings.frame_rate = Rational::new(3, 1);
        child.sequence.settings.resolution = Resolution { width: 3, height: 1 };
        child.sequence.settings.color.working_color_space = space;
        let child_id = child.sequence.id;
        timeline.media.extend(child.media);
        replace_left_with_child(&mut timeline, child.sequence);
        refresh_test_execution_snapshot(&mut timeline, false);
        let mut reference = timeline.clone();
        reference.sequence.video_transitions[0].transition_type =
            VideoTransitionType::CrossDissolve;
        reference
            .sequences
            .iter_mut()
            .find(|child| child.id == child_id)
            .unwrap()
            .video_transitions[0]
            .transition_type = VideoTransitionType::CrossDissolve;
        refresh_test_execution_snapshot(&mut reference, false);
        let expected = render(&reference, 7, None, &ExecutionCancellationToken::new()).unwrap();
        let parent_before = prefix.load(Ordering::SeqCst);
        let child_before = child_prefix.load(Ordering::SeqCst);
        let actual = render(&timeline, 8, None, &ExecutionCancellationToken::new())
            .expect("nested named callback must reenter the same original source owner");
        assert_working_pixels_match(&actual, &expected);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(child_calls.load(Ordering::SeqCst), 1);
        assert_eq!(prefix.load(Ordering::SeqCst) - parent_before, 2);
        assert_eq!(child_prefix.load(Ordering::SeqCst) - child_before, 1);
    }
}

#[test]
fn export_named_child_metadata_skips_missing_pixels_and_failed_sources_do_not_replay() {
    for metadata in [true, false] {
        let (_dir, mut timeline, calls, prefix) =
            fixture(TimelineTime::new(7, 4).unwrap(), metadata, false, false);
        let mut child = Sequence::new("late child with unavailable pixels");
        child.settings.frame_rate = Rational::new(3, 1);
        child.settings.resolution = Resolution { width: 3, height: 1 };
        let mut media = timeline.sequence.video_tracks[1].clips[0].clone();
        media.id = mondrian_core::ClipId::new();
        child.video_tracks[0].add_clip(media).unwrap();
        replace_left_with_child(&mut timeline, child);
        refresh_test_execution_snapshot(&mut timeline, false);
        let path = timeline.media.values().next().unwrap().path.clone();
        std::fs::remove_file(path).unwrap();
        let result = render(&timeline, 8, None, &ExecutionCancellationToken::new());
        if metadata {
            result.expect("empty ROI must not evaluate or decode the child image");
        } else {
            assert!(
                result.is_err(),
                "missing child history cannot become current pixels or absence"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            prefix.load(Ordering::SeqCst),
            1,
            "no historical DSP on a failed source loan"
        );
    }
}

#[test]
fn export_named_title_metadata_skips_raster_and_unfrozen_pixels_fail_explicitly() {
    for metadata in [true, false] {
        let (_dir, mut timeline, calls, prefix) =
            fixture(TimelineTime::new(7, 4).unwrap(), metadata, false, false);
        replace_left_with_title(&mut timeline);
        // The original reference session intentionally has no frozen font faces.
        // An empty-ROI metadata query must not try to manufacture source pixels.
        let result = render(&timeline, 8, None, &ExecutionCancellationToken::new());
        if metadata {
            result.expect("title metadata does not require a raster");
        } else {
            let error = result.unwrap_err();
            assert!(
                error.contains("Basic Title generation failed closed"),
                "{error}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            prefix.load(Ordering::SeqCst),
            1,
            "no historical DSP before producer success"
        );
    }
}
