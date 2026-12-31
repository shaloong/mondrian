use super::*;
use crate::data_plane::DataMatteGrade;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryRole, AuxiliarySampling, EffectGpuSpatialPass, EffectGpuStage,
};
use mondrian_core::{
    automation::{Keyframe, PropertyHost, PropertyMutation},
    TimelineTime, WorkingColorSpace,
};

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn mutate(effect: &mut EffectNode, name: &str, value: PropertyValue) {
    effect
        .apply_property_mutation(PropertyMutation::SetStaticValue {
            path: effect.effect_type.property_path(name),
            value,
        })
        .unwrap();
}

fn check_single(effect: &EffectNode, time: TimelineTime, expected: DataMatteGrade) {
    let graph = compile_clip_effect_graph(std::slice::from_ref(effect), &[], time, SPACE).unwrap();
    assert!(!graph.graph().is_identity());
    let [slot] = graph.auxiliary_inputs() else {
        panic!("expected one data plane");
    };
    assert!(slot.required());
    assert_eq!(slot.time_offset(), TimelineTime::ZERO);
    assert_eq!(slot.role(), AuxiliaryRole::Map);
    assert_eq!(
        slot.sampling(),
        AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    );
    let (stage, plane) = graph.data_plane_binding(slot.slot()).unwrap();
    assert_eq!(stage.stage_index(), 0);
    assert_eq!(plane, expected.plane());
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::DataMatte { grade, external_slot },
        ..
    }] = pipeline.stages()
    else {
        panic!("expected one resident data matte pass");
    };
    assert_eq!(*external_slot, Some(slot.slot()));
    assert_eq!(*grade, expected);
}

#[test]
fn depth_matte_defaults_and_depth_animation_reach_the_compiled_graph() {
    let mut node = instantiate_effect_node(EffectType::DepthMatte).unwrap();
    assert_eq!(node.properties.iter().count(), 3);
    check_single(
        &node,
        TimelineTime::ZERO,
        DataMatteGrade::depth(0., 0., false).unwrap(),
    );
    let frame = |n| TimelineTime::new(n, 24).unwrap();
    for (i, value) in [(0, -2.), (8, 8.)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: node.effect_type.property_path("depth"),
            keyframe: Keyframe::linear(frame(i), PropertyValue::Float(value)),
        })
        .unwrap();
    }
    mutate(&mut node, "feather", PropertyValue::Float(1.25));
    mutate(&mut node, "invert", PropertyValue::Bool(true));
    check_single(
        &node,
        frame(4),
        DataMatteGrade::depth(3., 1.25, true).unwrap(),
    );
}
