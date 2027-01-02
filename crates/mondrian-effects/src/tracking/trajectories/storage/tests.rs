use super::*;
use crate::{
    instantiate_effect_node,
    tracking::{trajectories::PointSample, PointMatch},
};
use mondrian_core::{AssetId, MediaFileChangeStamp, MediaFileFingerprint, MediaFileObjectIdentity};

fn set(effect: &mut EffectNode, name: &str, value: PropertyValue) {
    effect
        .set_static_value_by_parameter(&EffectType::PointTracker.parameter_id(name).unwrap(), value)
        .unwrap();
}

fn fixture() -> (EffectNode, PointTrackAnalysis) {
    let mut effect = instantiate_effect_node(EffectType::PointTracker).unwrap();
    assert_eq!(effect_tracks(&effect).unwrap(), None);
    assert!(!PointTrackAnalysis::has_current_record(&effect));
    let source = AnalysisSource {
        asset: AssetId::new(),
        video_stream: 2,
        media: MediaFileFingerprint {
            len: Some(201),
            modified_secs: Some(1),
            modified_nanos: Some(2),
            object_identity: Some(MediaFileObjectIdentity::Unix { device: 1, inode: 2 }),
            change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 4, nanoseconds: 0 }),
        },
    };
    let sample = PointSample {
        time: TimelineTime::ZERO,
        observations: Box::new([PointMatch::Tracked {
            position: [0.5, 0.5],
            confidence: 1.,
            round_trip_error_px: 0.,
        }]),
    };
    let tracks = serde_json::from_value(serde_json::json!({
        "request": TrackRequest::from_effect(&effect).unwrap(),
        "raster": [64, 32],
        "samples": [sample]
    }))
    .unwrap();
    let analysis = PointTrackAnalysis::new(
        source,
        [1; 32],
        TimelineTime::ONE,
        Box::new([SourceSampleTarget::covering(TimelineTime::ZERO)]),
        tracks,
    )
    .unwrap();
    effect.params["other"] = Value::Bool(true);
    analysis.store_in_effect(&mut effect).unwrap();
    (effect, analysis)
}

#[test]
fn point_tracker_replay_preserves_graph_identity_and_binds_the_actual_grid() {
    use crate::{
        lower_effect_graph_to_gpu_pipeline, EffectGpuSpatialPass, EffectGpuStage,
        PreparedEffectProgram,
    };
    let (effect, analysis) = fixture();
    let prepare = |node| {
        PreparedEffectProgram::prepare(&[node], &[], mondrian_core::WorkingColorSpace::LinearRec709)
            .unwrap()
            .evaluate(TimelineTime::ZERO)
            .unwrap()
    };
    let graph = prepare(effect.clone());
    let reopened = prepare(serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap());
    assert_eq!(
        graph.semantic_fingerprint(),
        reopened.semantic_fingerprint()
    );
    assert_eq!(
        graph.analysis_sources().collect::<Vec<_>>(),
        [analysis.source()]
    );
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(pipeline.requires_image_sampling());
    let [EffectGpuStage::Spatial {
        pass: pass @ EffectGpuSpatialPass::PointTrails { sampling: None, .. },
        ..
    }] = pipeline.stages()
    else {
        panic!("expected a single deferred point overlay")
    };
    assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (0, 0));
    let mut hidden = effect;
    set(&mut hidden, "show_tracks", PropertyValue::Bool(false));
    let bypass = prepare(hidden);
    assert!(bypass.graph().is_identity());
    assert_ne!(graph.semantic_fingerprint(), bypass.semantic_fingerprint());
}

#[test]
fn point_tracking_reopens_with_the_same_evidence_and_separate_display_controls() {
    let (effect, analysis) = fixture();
    let mut reopened: EffectNode =
        serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
    assert_eq!(reopened.params["other"], Value::Bool(true));
    assert_eq!(TrackRequest::smoothing_radius(&reopened).unwrap(), 0);
    assert!(TrackRequest::show_tracks(&reopened).unwrap());
    set(&mut reopened, "smoothing", PropertyValue::Float(2.5));
    set(&mut reopened, "show_tracks", PropertyValue::Bool(false));
    assert_eq!(TrackRequest::smoothing_radius(&reopened).unwrap(), 3);
    assert!(!TrackRequest::show_tracks(&reopened).unwrap());
    assert!(PointTrackAnalysis::has_current_record(&reopened));
    assert_eq!(
        analysis.retained_bytes_estimate(),
        size_of::<PointTrackAnalysis>()
            + size_of::<SourceSampleTarget>()
            + size_of::<PointSample>()
            + size_of::<PointMatch>()
    );
    assert_eq!(effect_tracks(&reopened).unwrap(), Some(analysis));
}

#[test]
fn point_tracking_superseded_controls_cannot_replay_or_overwrite_a_record() {
    let (effect, analysis) = fixture();
    for (name, value) in [
        ("count", PropertyValue::Int(2)),
        ("search_radius", PropertyValue::Int(200)),
        ("reference_frame", PropertyValue::Int(9999)),
        ("match_mode", PropertyValue::Enum("luminance".into())),
        ("match_mode", PropertyValue::Enum("chroma".into())),
    ] {
        let mut edited = effect.clone();
        set(&mut edited, name, value);
        assert_eq!(effect_tracks(&edited).unwrap(), None);
        assert!(!PointTrackAnalysis::has_current_record(&edited));
        assert!(analysis.store_in_effect(&mut edited).is_err());
        assert_eq!(effect.params, edited.params);
    }
}

#[test]
fn point_tracking_rejects_damaged_evidence_even_after_a_control_edit() {
    let (mut effect, _) = fixture();
    set(&mut effect, "count", PropertyValue::Int(2));
    for (path, value) in [
        ("/revision", serde_json::json!(0)),
        ("/targets", serde_json::json!([])),
        ("/input_identity", serde_json::json!([1])),
        ("/tracks/raster", serde_json::json!([2049, 32])),
        ("/tracks/samples/0/observations", serde_json::json!([])),
        ("/end", serde_json::json!(TimelineTime::ZERO)),
    ] {
        let mut broken = effect.clone();
        *broken.params[RECORD_KEY].pointer_mut(path).unwrap() = value;
        assert!(effect_tracks(&broken).is_err(), "{path}");
    }
}
