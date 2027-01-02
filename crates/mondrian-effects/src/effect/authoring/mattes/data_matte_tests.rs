use super::*;
use crate::data_plane::{DataMatteGrade, PlaneKind};
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy, AuxiliaryResolution, AuxiliaryRole,
    AuxiliarySampling, EffectExecutionSession, EffectFloatFrameView, EffectFrameExtent,
    EffectGpuSpatialPass, EffectGpuStage, EffectProcessorControl, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{Keyframe, PropertyHost, PropertyMutation},
    ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace,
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

fn view(pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(pixels.len() as u32, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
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

#[test]
fn id_matte_original_channel_and_coverage_survive_serialization() {
    let mut node = instantiate_effect_node(EffectType::IdMatte).unwrap();
    assert_eq!(node.properties.iter().count(), 5);
    check_single(
        &node,
        TimelineTime::ZERO,
        DataMatteGrade::id(PlaneKind::MaterialId { coverage: false }, 0, 0., false).unwrap(),
    );
    mutate(
        &mut node,
        "channel",
        PropertyValue::Enum("object".to_owned()),
    );
    mutate(&mut node, "use_coverage", PropertyValue::Bool(true));
    mutate(&mut node, "id", PropertyValue::Int(32000));
    mutate(&mut node, "feather", PropertyValue::Float(32000.));
    mutate(&mut node, "invert", PropertyValue::Bool(true));
    let restored: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(restored, node);
    check_single(
        &restored,
        TimelineTime::ZERO,
        DataMatteGrade::id(PlaneKind::ObjectId { coverage: true }, 32000, 32000., true).unwrap(),
    );
    for name in ["channel", "use_coverage"] {
        let property = node.properties.property(&node.effect_type.property_path(name)).unwrap();
        assert!(!property.descriptor.schema.is_animatable);
    }
    for (key, value) in [
        ("channel", PropertyValue::Enum("color".to_owned())),
        ("id", PropertyValue::Int(-1)),
        ("id", PropertyValue::Int(32001)),
        ("id", PropertyValue::Float(1.5)),
        ("feather", PropertyValue::Float(-0.1)),
        ("feather", PropertyValue::Float(32001.)),
    ] {
        let error = node
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: node.effect_type.property_path(key),
                value,
            })
            .expect_err("invalid data plane control");
        assert_eq!(
            node, restored,
            "rejected {key} unexpectedly changed state: {error:?}"
        );
    }
}

#[test]
fn data_matte_stacked_plane_roles_and_missing_input_are_explicit() {
    let mut depth = instantiate_effect_node(EffectType::DepthMatte).unwrap();
    mutate(&mut depth, "depth", PropertyValue::Float(2.));
    let mut id = instantiate_effect_node(EffectType::IdMatte).unwrap();
    mutate(&mut id, "use_coverage", PropertyValue::Bool(true));
    let graph = compile_clip_effect_graph(&[depth, id], &[], TimelineTime::ZERO, SPACE).unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 2);
    for (i, kind) in [PlaneKind::Depth, PlaneKind::MaterialId { coverage: true }]
        .into_iter()
        .enumerate()
    {
        let (stage, plane) = graph.data_plane_binding(i as u32).unwrap();
        assert_eq!(stage.stage_index(), i);
        assert_eq!(plane, kind);
    }
    assert!(graph.data_plane_binding(2).is_none());
    let input = [[-0.4, 2.5, 0.3, 0.5]; 4];
    let depths = [[1., 0., 0., 1.], [3., 0., 0., 1.]];
    let ids = [
        [0., 0., 0.25, 1.],
        [0., 1., 1., 1.],
        [0., 0., 1., 1.],
        [0.; 4],
    ];
    let map = |slot, frame| AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame::new(
            frame,
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ),
    };
    let planes = [map(1, view(&ids)), map(0, view(&depths))];
    let execute = |bindings: &[AuxiliaryFloatInput<'_>]| {
        EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
            view(&input),
            &graph,
            0,
            bindings,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(execute(&planes[..1]).is_err());
    let result = execute(&planes).unwrap();
    let mut expected = input;
    for (p, a) in expected.iter_mut().zip([0.125, 0., 0., 0.]) {
        p[3] = a;
    }
    assert_eq!(result.pixels(), &expected);
}
