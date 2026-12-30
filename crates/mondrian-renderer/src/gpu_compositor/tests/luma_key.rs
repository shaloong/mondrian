use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{compile_clip_effect_graph, EffectNode, EffectNodeExt, EffectType};

#[test]
fn spatial_chain_luma_key_executes_the_authored_mask_and_feather_on_device() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for luma key");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    for (kind, thin, feather, visible, surround) in [
        ("brighter", 0., 0., true, false),
        ("darker", 0.5, 0., true, false),
        ("similar", -1.625, 0.125, true, false),
        ("dissimilar", 0.25, 100., true, false),
        ("darker", -5., 10.5, true, true),
        // The source contains an alpha hole every fifth pixel. At maximum
        // erosion no retained sample can be further than five pixels away.
        ("brighter", 5., 0., false, false),
    ] {
        let mut key = EffectNode::with_defaults(EffectType::LumaKey);
        for (parameter, value) in [
            ("key_type", PropertyValue::Enum(kind.into())),
            ("threshold_levels", PropertyValue::Float(122.)),
            ("tolerance_levels", PropertyValue::Float(22.)),
            ("edge_thin", PropertyValue::Float(thin)),
            ("edge_feather", PropertyValue::Float(feather)),
        ] {
            key.set_static_value_by_parameter(
                &EffectType::LumaKey.parameter_id(parameter).unwrap(),
                value,
            )
            .unwrap();
        }
        let nodes = if surround {
            vec![
                EffectNode::with_defaults(EffectType::Invert),
                key,
                EffectNode::with_defaults(EffectType::Invert),
            ]
        } else {
            vec![key]
        };
        let graph = compile_clip_effect_graph(
            &nodes,
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let draws = if feather == 0. { 1 } else { 8 };
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(127, 57),
            &graph,
            draws,
            visible,
            |plan| {
                assert_eq!(plan.spatial_passes, draws);
                assert_eq!(plan.point_stages, if surround { 2 } else { 0 });
                let extra = if feather > 0. {
                    4096 * 2160 * 16 + 6 * 80 + super::super::MASK_COMPOSITE_CONTROL_BYTES
                } else {
                    0
                };
                assert_eq!(plan.scratch_bytes, 32 + extra);
            },
        );
    }
}
