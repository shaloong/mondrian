use super::*;
use mondrian_core::{
    AssetId, ColorSpace, PropertyHost, PropertyMutation, PropertyValue, TimeScale,
};
use mondrian_effects::{
    instantiate_effect_node, lower_effect_graph_to_gpu_pipeline, EffectGpuSpatialPass,
    EffectGpuStage, EffectGraphBuildError, EffectNode, EffectType, PreparedEffectProgram,
};
use mondrian_media::DecodedVideoRangeContract;

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn set(node: &mut EffectNode, name: &str, value: PropertyValue) {
    node.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: EffectType::PointTracker.property_path(name),
        value,
    })
    .unwrap();
}

#[test]
fn point_tracker_missing_analysis_is_visible_in_preview_and_strict_for_delivery() {
    let mut node = instantiate_effect_node(EffectType::PointTracker).unwrap();
    let nodes = std::slice::from_ref(&node);
    assert!(matches!(
        PreparedEffectProgram::prepare(nodes, &[], SPACE),
        Err(EffectGraphBuildError::ResourceUnavailable { .. })
    ));
    let preview = PreparedEffectProgram::prepare_for_auxiliary_preview(nodes, &[], SPACE).unwrap();
    assert!(preview.evaluate(TimelineTime::ZERO).unwrap().graph().is_identity());
    set(&mut node, "show_tracks", PropertyValue::Bool(false));
    let hidden = PreparedEffectProgram::prepare(&[node], &[], SPACE).unwrap();
    assert!(hidden.evaluate(TimelineTime::ZERO).unwrap().graph().is_identity());
}

#[test]
fn point_tracker_prepares_real_measurements_and_rejects_retimed_or_stale_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = crate::media_analysis::translation_fixture(dir.path());
    let duration = TimelineTime::new(4, 10).unwrap();
    let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, duration).unwrap();
    let rate = Rational::new(10, 1);
    let mut node = instantiate_effect_node(EffectType::PointTracker).unwrap();
    set(&mut node, "search_radius", PropertyValue::Int(10));
    set(&mut node, "reference_frame", PropertyValue::Int(2));
    let request = TrackRequest::from_effect(&node).unwrap();
    let source = AnalysisSource {
        asset: clip.media_asset_id().unwrap(),
        video_stream: 0,
        media: MediaFileFingerprint::capture(&path),
    };
    let job = PointCapture::new(
        &clip,
        rate,
        PointTrackingInput {
            source,
            color: PreviewSourceColorContract::new(
                ColorSpace::Rec709,
                DecodedVideoRangeContract::OverrideLimited,
            ),
            alpha: AlphaInterpretation::Auto,
            engine: ColorEngine::default(),
            working_space: SPACE,
            tone_map: false,
        },
        request.clone(),
    )
    .unwrap();
    let record = job
        .analyze_media(
            &path,
            &mut PreviewDecodeSessionContext::new(),
            &ExecutionCancellationToken::new(),
            |_, _| {},
        )
        .unwrap();
    record.store_in_effect(&mut node).unwrap();
    set(&mut node, "smoothing", PropertyValue::Float(2.));
    let program = PreparedEffectProgram::prepare(std::slice::from_ref(&node), &[], SPACE).unwrap();
    for t in [
        TimelineTime::new(2, 10).unwrap(),
        TimelineTime::new(7, 20).unwrap(),
    ] {
        let graph = program.evaluate(t).unwrap();
        assert_eq!(graph.analysis_sources().collect::<Vec<_>>(), [source]);
        let gpu = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(gpu.requires_image_sampling());
        assert!(matches!(
            gpu.stages(),
            [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::PointTrails { sampling: None, .. },
                ..
            }]
        ));
    }
    assert!(program.evaluate(duration).is_err());
    record.validate_clip(&clip, rate, &request).unwrap();
    clip.set_constant_source_time_map(duration, TimeScale::NEGATIVE_ONE).unwrap();
    assert!(matches!(
        record.validate_clip(&clip, rate, &request),
        Err(PointCaptureError::Stale)
    ));
    set(&mut node, "search_radius", PropertyValue::Int(11));
    assert!(matches!(
        PreparedEffectProgram::prepare(&[node], &[], SPACE),
        Err(EffectGraphBuildError::ResourceUnavailable { .. })
    ));
}
