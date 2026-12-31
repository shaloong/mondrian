use super::*;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    EffectGpuSpatialPass, EffectGpuStage,
};
use mondrian_core::{AssetId, WorkingColorSpace};

#[test]
fn wave_world_has_a_real_surface_and_an_optional_temporal_ground_port() {
    let kind = EffectType::WaveWorld;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    assert_eq!(node.properties.iter().count(), 34);
    for bound in [false, true] {
        if bound {
            node.set_static_value_by_parameter(
                &kind.parameter_id("ground").unwrap(),
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: Default::default(),
                }),
            )
            .unwrap();
        }
        let decoded: EffectNode =
            serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
        let graph = compile_clip_effect_graph(
            &[decoded],
            &[],
            TimelineTime::ONE,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::WaveWorld { grade, slots },
            ..
        }] = pipeline.stages()
        else {
            panic!("missing simulated field")
        };
        assert_eq!(slots.as_ref(), [bound.then_some(0)]);
        assert_eq!(grade.heights().len(), 1600);
        assert!(grade.heights().iter().any(|h| h.abs() > 1.0e-4));
    }
}
