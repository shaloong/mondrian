use super::*;
use crate::{instantiate_effect_node, tracking::AnalysisSource, EffectType};
use mondrian_core::{
    AssetId, MediaFileChangeStamp, MediaFileFingerprint, MediaFileObjectIdentity, PropertyValue,
    SourceSampleTarget,
};

fn source() -> AnalysisSource {
    AnalysisSource {
        asset: AssetId::new(),
        video_stream: 3,
        media: MediaFileFingerprint {
            len: Some(250),
            modified_secs: Some(1),
            modified_nanos: Some(2),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 4, nanoseconds: 0 }),
        },
    }
}

fn rolling_record() -> MotionRecord {
    let times = [TimelineTime::ZERO, TimelineTime::ONE_THIRD];
    let tracks = MotionAnalysis::measure::<TrackingError>(
        MotionRequest::Rolling { detailed: false },
        &times,
        |_| PointTrackingFrame::from_rgba_f32(64, 32, &vec![1.; 64 * 32 * 4]),
        || false,
        |_, _| {},
    )
    .unwrap();
    MotionRecord::new(
        source(),
        [3; 32],
        TimelineTime::ONE,
        Box::new(times.map(SourceSampleTarget::covering)),
        tracks,
        mondrian_core::ResolvedPictureGeometry::resolve(
            mondrian_core::Resolution::FHD,
            mondrian_core::PictureStreamMetadata {
                orientation: mondrian_core::PictureOrientation::RotateClockwise90,
                sample_aspect_ratio: mondrian_core::SampleAspectRatio::new(4, 3),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn clip_motion_payload_roundtrip_checks_algorithm_timing_and_retained_bytes() {
    let record = rolling_record();
    let mut effect = instantiate_effect_node(EffectType::RollingShutterRepair).unwrap();
    assert_eq!(effect_motion(&effect).unwrap(), None);
    record.store_in_effect(&mut effect).unwrap();
    assert!(MotionRecord::has_current_record(&effect));
    let reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
    let recovered = effect_motion(&reopened).unwrap().unwrap();
    assert_eq!(recovered, record);
    assert_eq!(recovered.picture().display_extent(), [1080., 2560.]);
    let MotionAnalysis::Rolling(tracks) = recovered.tracks() else {
        panic!("wrong algorithm");
    };
    assert_eq!(
        recovered.retained_bytes_estimate(),
        std::mem::size_of::<MotionRecord>()
            + std::mem::size_of_val(recovered.targets())
            + tracks.retained_bytes()
    );
    let mut wrong = instantiate_effect_node(EffectType::AutoReframe).unwrap();
    assert!(record.store_in_effect(&mut wrong).is_err());
    wrong.params[MotionAnalysis::KEY] = effect.params[MotionAnalysis::KEY].clone();
    assert!(!MotionRecord::has_current_record(&wrong));
    assert!(effect_motion(&wrong).is_err());
}

#[test]
fn clip_motion_broken_evidence_is_an_error_even_if_the_measurement_controls_changed() {
    let record = rolling_record();
    let mut effect = instantiate_effect_node(EffectType::RollingShutterRepair).unwrap();
    record.store_in_effect(&mut effect).unwrap();
    effect
        .set_static_value_by_parameter(
            &effect.effect_type.parameter_id("detailed").unwrap(),
            PropertyValue::Bool(true),
        )
        .unwrap();
    assert!(effect_motion(&effect).unwrap().is_none());
    assert!(!MotionRecord::has_current_record(&effect));
    for (path, mutated) in [
        ("/revision", serde_json::json!(2)),
        ("/picture", serde_json::Value::Null),
        ("/picture/aspect", serde_json::json!([4, 0])),
        ("/picture/resolution/height", serde_json::json!(0)),
        ("/picture/orientation", serde_json::json!("unsupported")),
        ("/end", serde_json::json!(TimelineTime::ONE_THIRD)),
        ("/targets", serde_json::json!([])),
        ("/input_identity", serde_json::json!([1, 2])),
        (
            "/tracks/rolling/times/1",
            serde_json::json!(TimelineTime::ZERO),
        ),
    ] {
        let mut broken = effect.clone();
        *broken.params[MotionAnalysis::KEY].pointer_mut(path).unwrap() = mutated;
        assert!(effect_motion(&broken).is_err(), "{path}");
    }
}

#[test]
fn clip_motion_requests_are_typed_and_reject_references_past_the_clip() {
    for (kind, expected) in [
        (
            EffectType::PlanarTracker,
            MotionRequest::Planar(PlanarRequest::default()),
        ),
        (
            EffectType::AutoReframe,
            MotionRequest::Reframe(ReframeRequest::default()),
        ),
    ] {
        let mut effect = instantiate_effect_node(kind).unwrap();
        assert_eq!(MotionRequest::from_effect(&effect).unwrap(), expected);
        effect
            .set_static_value_by_parameter(
                &effect.effect_type.parameter_id("reference_frame").unwrap(),
                PropertyValue::Int(2),
            )
            .unwrap();
        let request = MotionRequest::from_effect(&effect).unwrap();
        request.validate(3).unwrap();
        assert!(request.validate(2).is_err());
    }
}
