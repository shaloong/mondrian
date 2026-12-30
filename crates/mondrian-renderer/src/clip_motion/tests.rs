use super::*;
use mondrian_core::{AssetId, ColorSpace, PropertyValue, TimeScale};
use mondrian_effects::{instantiate_effect_node, tracking::motion::MotionRequest, EffectType};
use mondrian_media::DecodedVideoRangeContract;

fn input(path: &Path, clip: &Clip) -> ClipAnalysisInput {
    ClipAnalysisInput {
        picture: mondrian_core::ResolvedPictureGeometry::square(mondrian_core::Resolution {
            width: 160,
            height: 96,
        })
        .unwrap(),
        media: AnalysisMediaInput {
            source: AnalysisSource {
                asset: clip.media_asset_id().unwrap(),
                video_stream: 0,
                media: MediaFileFingerprint::capture(path),
            },
            color: PreviewSourceColorContract::new(
                ColorSpace::Rec709,
                DecodedVideoRangeContract::OverrideLimited,
            ),
            alpha: AlphaInterpretation::Auto,
            engine: ColorEngine::default(),
            working_space: WorkingColorSpace::LinearRec709,
            tone_map: false,
        },
    }
}

fn set(effect: &mut EffectNode, name: &str, value: PropertyValue) {
    effect
        .set_static_value_by_parameter(&effect.effect_type.parameter_id(name).unwrap(), value)
        .unwrap();
}

#[test]
fn clip_motion_decodes_and_revalidates_each_algorithm_without_persisting_frames() {
    let dir = tempfile::tempdir().unwrap();
    let (path, extent) = crate::media_analysis::translation_fixture(dir.path());
    let duration = TimelineTime::new(4, 10).unwrap();
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, duration).unwrap();
    let rate = Rational::new(10, 1);
    let original = input(&path, &clip);
    let mut decoder = PreviewDecodeSessionContext::new();
    for (kind, parameter, value, playback) in [
        (
            EffectType::PlanarTracker,
            "expansion",
            PropertyValue::Float(10.),
            "smoothing",
        ),
        (
            EffectType::RollingShutterRepair,
            "detailed",
            PropertyValue::Bool(true),
            "rate",
        ),
        (
            EffectType::AutoReframe,
            "sensitivity",
            PropertyValue::Float(40.),
            "smoothing",
        ),
    ] {
        let mut effect = instantiate_effect_node(kind).unwrap();
        assert!(!ClipAnalysisRecord::has_record(&effect));
        let request = MotionRequest::from_effect(&effect).unwrap();
        let capture = ClipAnalysisCapture::new(&clip, rate, original.clone(), request).unwrap();
        let mut events = Vec::new();
        let record = capture
            .analyze_media(
                &path,
                &mut decoder,
                &ExecutionCancellationToken::new(),
                |n, count| events.push((n, count)),
            )
            .unwrap();
        assert_eq!(events, [(1, 4), (2, 4), (3, 4), (4, 4)]);
        record.store_in_effect(&mut effect).unwrap();
        set(&mut effect, playback, PropertyValue::Float(25.));
        let bytes = serde_json::to_vec(&effect).unwrap();
        let mut reopened: EffectNode = serde_json::from_slice(&bytes).unwrap();
        assert!(ClipAnalysisRecord::has_record(&reopened));
        let saved = ClipAnalysisRecord::from_effect(&reopened).unwrap().unwrap();
        assert_eq!(saved.picture(), original.picture);
        let output = saved.validate_for(&capture).unwrap();
        let mut measured = clip.clone();
        let mut node = reopened.clone();
        let rolling = node.effect_type == EffectType::RollingShutterRepair;
        let planar = node.effect_type == EffectType::PlanarTracker;
        if rolling {
            // A zero-strength frame does not emit MotionWarp at all.
            set(&mut node, "rate", PropertyValue::Float(0.));
        }
        if planar {
            // A measurement alone never warps the source. An old schedule
            // must only prevent a subsequent transfer, not playback.
            measured
                .set_constant_source_time_map(duration, TimeScale::NEGATIVE_ONE)
                .unwrap();
        }
        measured.add_effect_node(node);
        let mut sequence = mondrian_timeline::Sequence::new("Replay");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks[0].add_clip(measured).unwrap();
        let program = crate::prepared_visual_program::tests::prepare_stable(&sequence);
        let plan = crate::evaluate_prepared_visual_program(
            &program,
            crate::TimelineEvaluationRequest::export(mondrian_core::FramePosition::new(
                0,
                sequence.time_base(),
            )),
        )
        .unwrap();
        let [crate::TimelineRenderPlanElement::Media(media)] = plan.elements.as_slice() else {
            panic!("measurement lost its original media")
        };
        if rolling || planar {
            assert!(media.effect_graph.graph().is_identity());
        }
        assert_eq!(media.analysis.is_none(), planar);
        if !planar {
            let evidence = media.analysis.as_ref().unwrap();
            assert_eq!(**evidence, saved.replay_evidence());
            evidence.validate(&original).unwrap();
        }
        assert_eq!(output.raster(), extent);
        assert_eq!(output.frame_count(), 4);

        for i in 0..4 {
            assert_eq!(
                output.time_at(i),
                Some(TimelineTime::new(i as i64, 10).unwrap())
            );
        }
        assert_eq!(saved.validate_clip(&clip, rate, &request).unwrap(), output);
        assert!(matches!(
            (request, output),
            (MotionRequest::Planar(_), MotionAnalysis::Planar(_))
                | (MotionRequest::Rolling { .. }, MotionAnalysis::Rolling(_))
                | (MotionRequest::Reframe(_), MotionAnalysis::Reframe(_))
        ));
        let mut reversed = clip.clone();
        reversed
            .set_constant_source_time_map(duration, TimeScale::NEGATIVE_ONE)
            .unwrap();
        assert!(matches!(
            saved.validate_clip(&reversed, rate, &request),
            Err(ClipAnalysisError::Stale)
        ));
        assert!(matches!(
            saved.validate_clip(&clip, Rational::new(20, 1), &request),
            Err(ClipAnalysisError::Stale)
        ));
        let mut source = original.media.source;
        source.video_stream = 1;
        for changed in [
            ClipAnalysisInput {
                media: AnalysisMediaInput {
                    alpha: AlphaInterpretation::Premultiplied,
                    ..original.media.clone()
                },
                ..original.clone()
            },
            ClipAnalysisInput {
                picture: mondrian_core::ResolvedPictureGeometry::resolve(
                    original.picture.encoded_resolution(),
                    mondrian_core::PictureStreamMetadata {
                        orientation: mondrian_core::PictureOrientation::RotateClockwise90,
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .unwrap(),
                ..original.clone()
            },
            ClipAnalysisInput {
                media: AnalysisMediaInput { source, ..original.media.clone() },
                ..original.clone()
            },
            ClipAnalysisInput {
                media: AnalysisMediaInput {
                    working_space: WorkingColorSpace::LinearRec2020,
                    ..original.media.clone()
                },
                ..original.clone()
            },
            ClipAnalysisInput {
                media: AnalysisMediaInput { tone_map: true, ..original.media.clone() },
                ..original.clone()
            },
            ClipAnalysisInput {
                picture: mondrian_core::ResolvedPictureGeometry::square(
                    mondrian_core::Resolution::FHD,
                )
                .unwrap(),
                ..original.clone()
            },
        ] {
            if let Some(proof) = &media.analysis {
                assert!(matches!(
                    proof.validate(&changed),
                    Err(ClipAnalysisError::Stale)
                ));
            }
            assert!(matches!(
                saved.validate_input(&changed),
                Err(ClipAnalysisError::Stale)
            ));
        }
        set(&mut reopened, parameter, value);
        assert!(!ClipAnalysisRecord::has_record(&reopened));
        assert!(ClipAnalysisRecord::from_effect(&reopened).unwrap().is_none());
        let unchanged = reopened.params.clone();
        assert!(record.store_in_effect(&mut reopened).is_err());
        assert_eq!(reopened.params, unchanged);
    }
}

#[test]
fn clip_motion_rejects_late_cancellation_and_subsequent_file_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = crate::media_analysis::translation_fixture(dir.path());
    let duration = TimelineTime::new(4, 10).unwrap();
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, duration).unwrap();
    let job = ClipAnalysisCapture::new(
        &clip,
        Rational::new(10, 1),
        input(&path, &clip),
        MotionRequest::Rolling { detailed: false },
    )
    .unwrap();
    let mut decoder = PreviewDecodeSessionContext::new();
    let token = ExecutionCancellationToken::new();
    let result = job.analyze_media(&path, &mut decoder, &token, |i, total| {
        if i == total {
            token.cancel();
        }
    });
    assert!(matches!(
        result,
        Err(ClipAnalysisError::Tracking(TrackingError::Canceled))
    ));
    drop(decoder);
    std::fs::write(&path, b"replacement").unwrap();
    let result = job.analyze_media(
        &path,
        &mut PreviewDecodeSessionContext::new(),
        &ExecutionCancellationToken::new(),
        |_, _| panic!("stale media reached analysis"),
    );
    assert!(matches!(result, Err(ClipAnalysisError::Stale)));
}
