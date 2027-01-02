use super::*;
use crate::{
    data_plane::PlaneKind, field_depth::FieldDepthGrade, AuxiliaryFloatFrame, AuxiliaryFloatInput,
    AuxiliaryPolicy, AuxiliaryResolution, EffectExecutionSession, EffectFloatFrameView,
    EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage, EffectProcessorControl,
    EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{Keyframe, PropertyHost, PropertyMutation},
    ColorFrameAlpha, ImageSampling,
};

fn field_node() -> EffectNode {
    crate::instantiate_effect_node(EffectType::FieldDepth).unwrap()
}
fn tt(frame: i64) -> TimelineTime {
    TimelineTime::new(frame, 25).unwrap()
}

#[test]
fn field_depth_zero_radius_skips_the_file_and_animation_activates_the_exact_plane() {
    let mut node = field_node();
    assert_eq!(node.properties.iter().count(), 4);
    for (key, value) in [
        ("focal_plane", 0.),
        ("max_radius", 0.),
        ("focal_plane_thickness", 0.),
        ("focal_bias", 50.),
    ] {
        let property = node.properties.property(&node.effect_type.property_path(key)).unwrap();
        assert_eq!(
            property.descriptor.schema.default_value,
            PropertyValue::Float(value)
        );
        assert!(property.descriptor.schema.is_animatable);
    }
    for (i, r) in [(0, 0.), (10, 4.)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: node.effect_type.property_path("max_radius"),
            keyframe: Keyframe::linear(tt(i), PropertyValue::Float(r)),
        })
        .unwrap();
    }
    node.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: node.effect_type.property_path("focal_plane"),
        value: PropertyValue::Float(4.),
    })
    .unwrap();
    let wire = serde_json::to_vec(&node).unwrap();
    let restored: EffectNode = serde_json::from_slice(&wire).unwrap();
    assert_eq!(restored, node);
    let compile = |frame| {
        crate::compile_clip_effect_graph(
            std::slice::from_ref(&restored),
            &[],
            tt(frame),
            WorkingColorSpace::LinearRec709,
        )
        .unwrap()
    };
    let off = compile(0);
    assert!(off.auxiliary_inputs().is_empty());
    let graph = compile(5);
    let [spec] = graph.auxiliary_inputs() else {
        panic!("missing source depth");
    };
    assert_eq!(spec.role(), crate::AuxiliaryRole::Map);
    assert_eq!(
        spec.sampling(),
        crate::AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    );
    assert!(spec.required());
    let (binding, kind) = graph.data_plane_binding(spec.slot()).unwrap();
    assert_eq!(kind, PlaneKind::Depth);
    assert_eq!(binding.stage_index(), 0);
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::FieldDepth { grade, external_slot },
        ..
    }] = pipeline.stages()
    else {
        panic!("expected exactly one field-depth pass");
    };
    assert_eq!(*grade, FieldDepthGrade::new(4., 2., 0., 50.).unwrap());
    assert_eq!(*external_slot, Some(spec.slot()));
    let input = [[1., 0., 0., 1.], [0., 0., 1., 1.], [0., 0., 1., 1.]];
    let depth = [[0., 0., 0., 1.], [4., 0., 0., 1.], [4., 0., 0., 1.]];
    let view = |pixels| {
        EffectFloatFrameView::new(
            EffectFrameExtent::new(3, 1),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            pixels,
        )
    };
    let slot = AuxiliaryFloatInput {
        slot: spec.slot(),
        raster: AuxiliaryFloatFrame::new(
            view(&depth),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ),
    };
    let run = |slots: &[AuxiliaryFloatInput<'_>]| {
        EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
            view(&input),
            &graph,
            0,
            slots,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(run(&[]).is_err());
    let output = run(&[slot]).unwrap();
    let edge = output.pixels()[1];
    assert!(edge[0] > 0. && edge[2] > 0.);
    assert!((edge[0] + edge[2] - 1.).abs() < 1e-6);
}

#[test]
fn field_depth_authoring_rejects_out_of_range_controls() {
    let mut node = field_node();
    for (key, bad) in [
        ("max_radius", -1.),
        ("max_radius", 1001.),
        ("focal_plane_thickness", 10001.),
        ("focal_bias", 101.),
    ] {
        assert!(node
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: node.effect_type.property_path(key),
                value: PropertyValue::Float(bad)
            })
            .is_err());
    }
}
