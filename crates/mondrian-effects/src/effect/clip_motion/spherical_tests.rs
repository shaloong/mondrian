use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    tracking::{motion::MotionRequest, PointTrackingFrame, TrackingError},
    EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage,
};
use mondrian_core::WorkingColorSpace;

fn time(i: i64) -> TimelineTime {
    TimelineTime::new(i, 24).unwrap()
}

fn set(effect: &mut EffectNode, key: &str, value: PropertyValue) {
    effect
        .set_static_value_by_parameter(&effect.effect_type.parameter_id(key).unwrap(), value)
        .unwrap();
}

#[test]
fn spherical_stabilizer_keeps_measurements_independent_of_projection_and_rejects_missing_evidence()
{
    let mut node = instantiate_effect_node(EffectType::SphericalStabilizer).unwrap();
    let compile = |e: &EffectNode| {
        compile_clip_effect_graph(
            std::slice::from_ref(e),
            &[],
            time(1),
            WorkingColorSpace::LinearRec709,
        )
    };
    assert!(matches!(
        compile(&node),
        Err(EffectGraphBuildError::ResourceUnavailable { .. })
    ));
    let times = [time(0), time(1), time(2)];
    let motion = MotionAnalysis::measure::<TrackingError>(
        MotionRequest::from_effect(&node).unwrap(),
        &times,
        |_| PointTrackingFrame::from_rgba_f32(128, 64, &vec![1.; 128 * 64 * 4]),
        || false,
        |_, _| {},
    )
    .unwrap();
    let record = test_record::record(motion, times, time(3));
    record.store_in_effect(&mut node).unwrap();
    assert!(compile(&node).unwrap().graph().is_identity());
    set(&mut node, "crop", PropertyValue::Enum("fixed".into()));
    set(&mut node, "keep_level", PropertyValue::Bool(false));
    set(&mut node, "smoothing", PropertyValue::Float(0.));
    for axis in ["all", "vertical", "horizontal"] {
        set(&mut node, "direction", PropertyValue::Enum(axis.into()));
        let node =
            serde_json::from_slice::<EffectNode>(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert_eq!(effect_motion(&node).unwrap().as_ref(), Some(&record));
        let graph = compile(&node).unwrap();
        assert_eq!(
            graph.analysis_sources().collect::<Vec<_>>(),
            [record.source()]
        );
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::MotionWarp { grade }, ..
        }] = pipeline.stages()
        else {
            panic!("one inverse projection required")
        };
        assert_eq!(
            grade.gpu_controls(EffectFrameExtent::new(128, 64))[0],
            [4., 0.9, 0.9, 1.]
        );
    }
    set(&mut node, "crop", PropertyValue::Enum("none".into()));
    assert!(compile(&node).unwrap().graph().is_identity());
}
