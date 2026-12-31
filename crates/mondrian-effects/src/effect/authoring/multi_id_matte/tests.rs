use super::*;
use crate::{
    data_plane::PlaneKind, AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy,
    AuxiliaryResolution, EffectExecutionSession, EffectFloatFrameView, EffectFrameExtent,
    EffectGpuSpatialPass, EffectGpuStage, EffectProcessorControl, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{Keyframe, PropertyHost, PropertyMutation},
    ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace,
};

fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.apply_property_mutation(PropertyMutation::SetStaticValue {
        path: node.effect_type.property_path(key),
        value,
    })
    .unwrap();
}

fn compile(node: &EffectNode, frame: i64) -> std::sync::Arc<crate::CompiledEffectGraph> {
    crate::compile_clip_effect_graph(
        std::slice::from_ref(node),
        &[],
        TimelineTime::new(frame, 25).unwrap(),
        WorkingColorSpace::LinearRec709,
    )
    .unwrap()
}

#[test]
fn multi_id_matte_empty_selection_is_identity_and_graph_keeps_the_exact_selection() {
    let mut node = crate::instantiate_effect_node(EffectType::MultiIdMatte).unwrap();
    assert_eq!(node.properties.iter().count(), 6);
    assert!(compile(&node, 0).auxiliary_inputs().is_empty());
    let id = node.properties.property(&node.effect_type.property_path("id_list")).unwrap();
    assert!(!id.descriptor.schema.is_animatable);
    set(
        &mut node,
        "id_list",
        PropertyValue::Text("glass,0xc0ffee12".into()),
    );
    let first = compile(&node, 0);
    let [spec] = first.auxiliary_inputs() else {
        panic!("missing original-media slot")
    };
    assert!(spec.required());
    assert_eq!(spec.role(), crate::AuxiliaryRole::Map);
    assert_eq!(
        spec.sampling(),
        crate::AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP
    );
    let list = first.multi_id_selection(spec.slot()).unwrap();
    let plane = first.data_plane_binding(spec.slot()).unwrap().1;
    assert_eq!(
        plane,
        PlaneKind::MultiId {
            mode: IdMode::Object,
            selection: list.fingerprint()
        }
    );
    assert_eq!(list.entries().len(), 2);
    set(
        &mut node,
        "id_list",
        PropertyValue::Text("C0FFEE12, glass, glass".into()),
    );
    assert_eq!(
        compile(&node, 0).data_plane_binding(spec.slot()).unwrap().1,
        plane
    );
    set(&mut node, "id_list", PropertyValue::Text("glass".into()));
    let other = compile(&node, 0);
    assert_ne!(other.data_plane_binding(spec.slot()).unwrap().1, plane);
    assert_ne!(first.semantic_fingerprint(), other.semantic_fingerprint());
    set(&mut node, "mode", PropertyValue::Enum("material".into()));
    set(&mut node, "channel", PropertyValue::Enum("blue".into()));
    for (i, value) in [(0, -5.), (10, 2.)] {
        node.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: node.effect_type.property_path("edge_expansion"),
            keyframe: Keyframe::linear(
                TimelineTime::new(i, 25).unwrap(),
                PropertyValue::Float(value),
            ),
        })
        .unwrap();
    }
    let restored: EffectNode = serde_json::from_slice(&serde_json::to_vec(&node).unwrap()).unwrap();
    assert_eq!(restored, node);
    let graph = compile(&restored, 5);
    let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::MultiIdMatte { grade, external_slot },
        ..
    }] = pipeline.stages()
    else {
        panic!("missing weighted ID spatial pass")
    };
    assert_eq!(*external_slot, Some(spec.slot()));
    assert_eq!(
        *grade,
        MultiIdMatteGrade::new(
            IdMode::Material,
            graph.multi_id_selection(spec.slot()).unwrap(),
            IdChannel::Blue,
            true,
            false,
            -1.5
        )
        .unwrap()
    );
}

#[test]
fn multi_id_matte_compiled_graph_uses_absolute_coverage_and_fails_closed() {
    let mut node = crate::instantiate_effect_node(EffectType::MultiIdMatte).unwrap();
    set(&mut node, "id_list", PropertyValue::Text("0x123".into()));
    assert!(crate::compile_clip_effect_graph(
        std::slice::from_ref(&node),
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709
    )
    .is_err());
    set(&mut node, "id_list", PropertyValue::Text("wall".into()));
    let graph = compile(&node, 0);
    let [spec] = graph.auxiliary_inputs() else {
        panic!("missing weighted ID source")
    };
    let input = [[1.5, -0.2, 0.3, 0.5]; 3];
    let weights = [[0.5, 0., 0., 1.], [0.25, 0., 0., 1.], [0.; 4]];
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
            view(&weights),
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
    assert_eq!(
        output.pixels(),
        &[input[0], [1.5, -0.2, 0.3, 0.25], [1.5, -0.2, 0.3, 0.]]
    );
}
