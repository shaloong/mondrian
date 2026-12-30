use crate::{
    lower_effect_graph_to_gpu_pipeline, lower_effect_graph_to_gpu_plan, EffectExecutionModes,
    EffectFrameContext, EffectGpuSpatialPass, EffectGpuStage, EffectNode, EffectNodeExt,
    EffectProjectGeometry, EffectRenderOp, EffectRoiPropagation, EffectTemporalInputExtent,
    EffectType, LutPreparationCache, PreparedEffectProgram,
};
use mondrian_core::{
    automation::{Keyframe, PropertyValue},
    Rational, SampleAspectRatio, TimelineTime, TimelineTimeRange, WorkingColorSpace,
};

#[test]
fn pixel_polly_legacy_animated_controls_lower_to_one_full_frame_kernel() {
    let kind = EffectType::PixelPolly;
    let mut node = EffectNode::with_defaults(kind.clone());
    let second = TimelineTime::new(1, 1).unwrap();
    let path = kind.property_path("force");
    for (time, value) in [(TimelineTime::ZERO, -50.), (second, 150.)] {
        node.properties
            .set_keyframe(&path, Keyframe::linear(time, PropertyValue::Double(value)))
            .unwrap();
    }
    node.set_static_value_by_parameter(
        &kind.parameter_id("start_time").unwrap(),
        PropertyValue::Double(0.25),
    )
    .unwrap();
    let mut serialized = serde_json::to_value(&node).unwrap();
    for (name, caption, old) in [
        ("force", "初速度（像素/秒）", "力度"),
        ("gravity", "重力加速度（像素/帧²）", "重力"),
        ("spinning", "旋转速度（度/秒）", "旋转速度"),
    ] {
        let saved = &mut serialized["properties"]["properties"][kind.property_path(name)]
            ["descriptor"]["display_name"];
        assert_eq!(saved.as_str(), Some(caption));
        *saved = old.into();
    }
    let restored: EffectNode = serde_json::from_value(serialized).unwrap();
    assert_eq!(restored.properties.iter().count(), 9);
    let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
        &[restored],
        &[],
        &[],
        &[],
        WorkingColorSpace::LinearRec709,
        EffectFrameContext::new(
            Rational::FPS_25,
            EffectProjectGeometry::new(47, 39, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(TimelineTime::ZERO, second).unwrap(),
        )
        .unwrap(),
        &LutPreparationCache::uncached(),
    )
    .unwrap();
    for (time, force, frames) in [
        (TimelineTime::ZERO, -50., 0),
        (TimelineTime::new(1, 4).unwrap(), 0., 3),
        (TimelineTime::new(1, 2).unwrap(), 50., 3),
    ] {
        let graph = program.evaluate(time).unwrap();
        let contract = graph.stage_bindings()[0].contract();
        assert_eq!(
            contract.execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(
            contract.temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
        assert!(!graph.requires_primary_temporal_execution());
        assert!(lower_effect_graph_to_gpu_plan(&graph).is_err());
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one spatial pass")
        };
        let EffectGpuSpatialPass::PixelPolly { grade } = pass else {
            panic!("unexpected pass {pass:?}")
        };
        assert_eq!(grade.time_seconds(), time.to_f64());
        assert_eq!(grade.frame_rate(), 25.);
        assert_eq!(grade.force(), force);
        assert_eq!(pass.name(), "pixel_polly");
        assert_eq!(
            (pass.horizontal_halo(), pass.vertical_halo()),
            (u32::MAX, u32::MAX)
        );
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::PixelPolly {
                grade: *grade
            }),
            frames
        );
    }
}
