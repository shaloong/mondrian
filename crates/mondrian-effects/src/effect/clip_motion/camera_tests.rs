use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    tracking::{camera::tests::camera_pixels, motion::MotionRequest, TrackingError},
    EffectGpuSpatialPass, EffectGpuStage,
};
use mondrian_core::{Resolution, WorkingColorSpace};

#[test]
fn camera_tracker_author_reopens_validated_evidence_and_binds_only_visible_diagnostics() {
    let times = [0, 1, 2].map(|i| TimelineTime::new(i, 24).unwrap());
    let compile = |n: &EffectNode| {
        compile_clip_effect_graph(
            std::slice::from_ref(n),
            &[],
            times[1],
            WorkingColorSpace::LinearRec709,
        )
    };
    let mut node = instantiate_effect_node(EffectType::CameraTracker).unwrap();
    let set = |n: &mut EffectNode, key: &str, value: PropertyValue| {
        n.set_static_value_by_parameter(
            &EffectType::CameraTracker.parameter_id(key).unwrap(),
            value,
        )
        .unwrap()
    };
    assert_eq!(node.properties.iter().count(), 10);
    assert!(compile(&node).unwrap().graph().is_identity());
    assert!(MotionRequest::from_effect(&node).is_err());
    set(&mut node, "horizontal_fov", PropertyValue::Float(65.23849));
    set(&mut node, "render_points", PropertyValue::Bool(true));
    assert!(matches!(
        compile(&node),
        Err(EffectGraphBuildError::ResourceUnavailable { .. })
    ));
    let picture = ResolvedPictureGeometry::resolve(
        Resolution { width: 256, height: 160 },
        Default::default(),
        None,
        None,
    )
    .unwrap();
    let measurement = MotionAnalysis::measure_on_picture::<TrackingError>(
        MotionRequest::from_effect(&node).unwrap(),
        &times,
        Some(picture),
        |i| Ok(camera_pixels(i)),
        || false,
        |_, _| {},
    )
    .unwrap();
    let record = test_record::record(measurement, times, TimelineTime::new(3, 24).unwrap());
    record.store_in_effect(&mut node).unwrap();
    let mut node =
        serde_json::from_slice::<EffectNode>(&serde_json::to_vec(&node).unwrap()).unwrap();
    for choice in ["measured", "projected"] {
        set(&mut node, "show_points", PropertyValue::Enum(choice.into()));
        assert_eq!(effect_motion(&node).unwrap().as_ref(), Some(&record));
        let graph = compile(&node).unwrap();
        assert_eq!(
            graph.analysis_sources().collect::<Vec<_>>(),
            [record.source()]
        );
        let gpu = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(matches!(
            gpu.stages(),
            [EffectGpuStage::Spatial { pass: EffectGpuSpatialPass::PointTrails { .. }, .. }]
        ));
    }
    set(&mut node, "point_size", PropertyValue::Float(0.));
    set(&mut node, "target_size", PropertyValue::Float(0.));
    assert!(compile(&node).unwrap().graph().is_identity());
    set(&mut node, "point_size", PropertyValue::Float(100.));
    set(&mut node, "detailed", PropertyValue::Bool(true));
    assert!(matches!(
        compile(&node),
        Err(EffectGraphBuildError::ResourceUnavailable { .. })
    ));
    set(&mut node, "render_points", PropertyValue::Bool(false));
    assert!(compile(&node).unwrap().graph().is_identity());
}
