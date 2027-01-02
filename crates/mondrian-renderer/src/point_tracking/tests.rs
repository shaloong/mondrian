use super::*;
use mondrian_core::{AssetId, ColorSpace, SourceSampleTarget, TimeScale};
use mondrian_effects::tracking::TrackingError;
use mondrian_effects::tracking::{trajectories::PointSeeds, PointTrackingSettings};
use mondrian_media::DecodedVideoRangeContract;
use std::path::Path;

fn time(n: i64) -> TimelineTime {
    TimelineTime::new(n, 10).unwrap()
}

fn input(path: &Path, clip: &Clip) -> PointTrackingInput {
    PointTrackingInput {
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
    }
}

fn capture(path: &Path, clip: &Clip) -> PointCapture {
    PointCapture::new(
        clip,
        Rational::new(10, 1),
        input(path, clip),
        TrackRequest {
            reference: 2,
            seeds: PointSeeds::Positions(Box::new([[0.5, 0.5], [0.25, 0.5], [0.65, 0.65]])),
            matching: PointTrackingSettings { search_radius: 10, ..Default::default() },
        },
    )
    .unwrap()
}

#[test]
fn point_tracking_decodes_both_sides_of_the_reference_and_checks_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (path, extent) = crate::media_analysis::translation_fixture(dir.path());
    let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, time(4)).unwrap();
    let job = capture(&path, &clip);
    let mut progress = Vec::new();
    let record = job
        .analyze_media(
            &path,
            &mut PreviewDecodeSessionContext::new(),
            &ExecutionCancellationToken::new(),
            |n, total| progress.push((n, total)),
        )
        .unwrap();
    assert_eq!(progress, [(1, 4), (2, 4), (3, 4), (4, 4)]);
    let json = serde_json::to_value(record).unwrap();
    assert_eq!(json["revision"], 2);
    assert!(json["tracks"]["request"].is_object());
    assert_eq!(json["targets"].as_array().unwrap().len(), 4);
    let legacy_input = serde_json::to_vec(&input(&path, &clip)).unwrap();
    let legacy_identity = blake3::derive_key("mondrian.point-tracking.input.v1", &legacy_input);
    assert_eq!(json["input_identity"], serde_json::json!(legacy_identity));
    let reopened: PointTrackRecord = serde_json::from_value(json.clone()).unwrap();
    let tracks = reopened.validate_for(&job).unwrap();
    let proof = reopened.replay_evidence();
    let mut actual = crate::clip_motion::ClipAnalysisInput {
        media: input(&path, &clip),
        picture: mondrian_core::ResolvedPictureGeometry::square(mondrian_core::Resolution::FHD)
            .unwrap(),
    };
    // v2 tracks are encoded-axis UV, independent of later display geometry.
    proof.validate(&actual).unwrap();
    actual.media.tone_map = !actual.media.tone_map;
    assert!(matches!(
        proof.validate(&actual),
        Err(PointCaptureError::Stale)
    ));
    assert_eq!(tracks.raster(), extent);
    assert_eq!(
        reopened.validate_clip(&clip, Rational::new(10, 1), job.request()).unwrap(),
        tracks,
    );
    assert!(matches!(
        reopened.validate_clip(&clip, Rational::new(20, 1), job.request()),
        Err(PointCaptureError::Stale)
    ));
    for i in 0..job.frame_count() {
        assert_eq!(tracks.samples()[i].time, time(i as i64));
        let motion = tracks.motion(i, 160. / 96., 0).unwrap();
        assert!(motion.support >= 2);
        assert!(
            (motion.translation[0] - 3. * (i as f64 - 2.)).abs() < 0.5,
            "{motion:?}"
        );
        assert!(
            motion.translation[1].abs() < 0.5
                && (motion.scale - 1.).abs() < 0.01
                && motion.angle.abs() < 0.01,
            "{motion:?}"
        );
    }
    let mut bad = json.clone();
    bad["revision"] = serde_json::json!(0);
    assert!(serde_json::from_value::<PointTrackRecord>(bad).is_err());
    let mut bad = json;
    bad["targets"].as_array_mut().unwrap().pop();
    assert!(serde_json::from_value::<PointTrackRecord>(bad).is_err());

    let mut changed_input = input(&path, &clip);
    changed_input.tone_map = true;
    let changed = PointCapture::new(
        &clip,
        Rational::new(10, 1),
        changed_input,
        job.request().clone(),
    )
    .unwrap();
    assert!(matches!(
        reopened.validate_for(&changed),
        Err(PointCaptureError::Stale)
    ));
    clip.set_constant_source_time_map(time(4), TimeScale::NEGATIVE_ONE).unwrap();
    let reversed = capture(&path, &clip);
    assert!(matches!(
        reopened.validate_clip(&clip, Rational::new(10, 1), job.request()),
        Err(PointCaptureError::Stale)
    ));
    assert_eq!(
        reversed.source_target(0).unwrap(),
        SourceSampleTarget::strict_predecessor(time(4))
    );
    assert!(matches!(
        reopened.validate_for(&reversed),
        Err(PointCaptureError::Stale)
    ));
}

#[test]
fn point_tracking_rejects_canceled_and_replaced_inputs_before_decoding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("revision.bin");
    std::fs::write(&path, b"first").unwrap();
    let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, time(4)).unwrap();
    let job = capture(&path, &clip);
    let run = |token: &ExecutionCancellationToken| {
        job.analyze_media(
            &path,
            &mut PreviewDecodeSessionContext::new(),
            token,
            |_, _| panic!("unexpected decode"),
        )
    };
    let token = ExecutionCancellationToken::new();
    token.cancel();
    assert!(matches!(
        run(&token),
        Err(PointCaptureError::Tracking(TrackingError::Canceled))
    ));
    std::fs::write(&path, b"replacement").unwrap();
    assert!(matches!(
        run(&ExecutionCancellationToken::new()),
        Err(PointCaptureError::Stale)
    ));
}
