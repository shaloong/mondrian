use super::*;
use crate::EffectFrameExtent;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    EffectGpuSpatialPass, EffectGpuStage, EffectType,
};
use mondrian_core::{
    AssetId, PropertyValue, TimelineTime, VisualSourceReference, WorkingColorSpace,
};

fn frame(size: [u32; 2], data: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(size[0], size[1]),
        straight_format(),
        ImageSampling::UNIT_SQUARE,
        data,
    )
}
fn env(mapping: EnvironmentMapping, pan: f32, filter: bool, d: f32) -> EnvironmentMapGrade {
    EnvironmentMapGrade::new(mapping, pan, filter, d).unwrap()
}

#[test]
fn environment_map_uses_the_actual_chart_and_applies_coverage_once() {
    let input = [[8., 0., 1., 0.25]];
    let chart = [[10., -1., 4., 0.5], [0., 999., 0., 0.]];
    let external = AuxiliaryFloatFrame::new(
        frame([2, 1], &chart),
        crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
    );
    let grade = env(EnvironmentMapping::Equirectangular, 180., true, 0.);
    let one = environment_map_frame_f32(frame([1, 1], &input), None, grade).unwrap();
    assert_eq!(one.pixels(), input);
    let out = environment_map_frame_f32(frame([1, 1], &input), Some(external), grade).unwrap();
    assert_eq!(out.pixels(), [[10., -1., 4., 0.0625]]);
    let bad = env(EnvironmentMapping::VerticalCross, 0., false, 0.);
    assert!(matches!(
        environment_map_frame_f32(frame([1, 1], &input), None, bad),
        Err(EffectFloatFrameError::EnvironmentLayoutMismatch { .. })
    ));
}

#[test]
fn environment_map_perspective_and_world_pan_preserve_poles_and_periodicity() {
    let chart = EnvironmentMapping::Equirectangular;
    let bounds = EffectRasterBounds::from_extent(EffectFrameExtent::new(5, 5));
    let project =
        |grade: EnvironmentMapGrade| grade.gpu_controls(bounds, ImageSampling::UNIT_SQUARE, false);
    assert_eq!(
        ray(&project(env(chart, 90., false, 500.)), 2.5, 2.5),
        [1., 0., 0.]
    );
    assert_eq!(
        project(env(chart, 90., false, 500.)),
        project(env(chart, -270., false, 500.))
    );
    let down =
        EnvironmentCamera::from_world_from_camera([[1., 0., 0.], [0., 0., 1.], [0., -1., 0.]], 72.)
            .unwrap();
    assert_eq!(
        ray(
            &project(env(chart, 0., true, -200.).with_camera(down)),
            2.5,
            2.5
        ),
        [0., -1., 0.]
    );
    let edge = |d| ray(&project(env(chart, 0., true, d)), 4.5, 2.5)[0];
    assert!(edge(-200.) > 0. && edge(-200.) < edge(0.) && edge(0.) < edge(500.));
    assert!(EnvironmentMapGrade::new(chart, 10001., false, 0.).is_none());
    assert!(EnvironmentMapGrade::new(chart, 0., false, f32::NAN).is_none());
}

#[test]
fn environment_map_preserves_both_topologies_and_freezes_only_directional_camera_state() {
    let kind = EffectType::EnvironmentMap;
    let asset = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: Default::default(),
    };
    let retimed = |n| VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: mondrian_core::VisualSourceRetime {
            time_offset: TimelineTime::new(n, 12).unwrap(),
            ..Default::default()
        },
    };
    for (source, slot) in [
        (VisualSourceReference::Unbound, None),
        (asset, Some(0)),
        (retimed(-1), Some(0)),
        (retimed(1), Some(0)),
    ] {
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 5);
        effect
            .set_static_value_by_parameter(
                &kind.parameter_id("environment").unwrap(),
                PropertyValue::VisualSource(source),
            )
            .unwrap();
        let reopened = serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
        let graph = compile_clip_effect_graph(
            &[reopened],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        assert!(graph.requires_scene_camera());
        assert!(!graph.requires_primary_temporal_execution());
        assert_eq!(
            graph.auxiliary_inputs().first().map(|input| input.time_offset()),
            source.retime().map(|r| r.time_offset)
        );
        assert!(!graph.requires_scene_lighting());
        let camera = EnvironmentCamera::from_world_from_camera(
            [[0., 0., 1.], [0., 1., 0.], [-1., 0., 0.]],
            120.,
        )
        .unwrap();
        let bound = graph.bind_scene_camera(camera);
        assert_ne!(bound.semantic_fingerprint(), graph.semantic_fingerprint());
        assert_eq!(
            bound.auxiliary_source_binding(0).map(|b| b.reference()),
            slot.map(|_| source)
        );
        let plan = lower_effect_graph_to_gpu_pipeline(&bound).unwrap();
        assert!(plan.requires_image_sampling());
        assert!(
            matches!(plan.stages(),[EffectGpuStage::Spatial { pass:EffectGpuSpatialPass::EnvironmentMap {external_slot,grade,..},.. }] if *external_slot==slot && grade.camera==camera)
        );
    }
}
