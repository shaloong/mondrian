use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{compile_clip_effect_graph, EffectNode, EffectNodeExt, EffectType};

#[test]
fn spatial_chain_auto_correct_executes_the_authored_histogram_on_device() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for Auto Correct");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    for (black, white, neutral, blend, surround) in [
        (0., 0., 0., 0., false),
        (0.1, 0.1, 0.25, 12.5, false),
        (7., 10., 1., 20., true),
    ] {
        let mut effect = EffectNode::with_defaults(EffectType::AutoCorrect);
        for (key, value) in [
            ("trim_black", black),
            ("trim_white", white),
            ("neutral_midtones", neutral),
            ("blend_with_original", blend),
        ] {
            effect
                .set_static_value_by_parameter(
                    &EffectType::AutoCorrect.parameter_id(key).unwrap(),
                    PropertyValue::Float(value),
                )
                .unwrap();
        }
        let nodes = if surround {
            vec![
                EffectNode::with_defaults(EffectType::Invert),
                effect,
                EffectNode::with_defaults(EffectType::Invert),
            ]
        } else {
            vec![effect]
        };
        let graph = compile_clip_effect_graph(
            &nodes,
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let draws = if neutral == 0. { 3 } else { 5 };
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(127, 73),
            &graph,
            draws,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, draws);
                assert_eq!(plan.point_stages, if surround { 2 } else { 0 });
                assert_eq!(
                    plan.scratch_bytes,
                    if neutral == 0. { 20820 } else { 23912 }
                );
            },
        );
    }
}
