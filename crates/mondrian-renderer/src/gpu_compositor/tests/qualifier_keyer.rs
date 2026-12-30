use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{compile_clip_effect_graph, EffectNode, EffectNodeExt, EffectType};

#[test]
fn spatial_chain_qualifier_keyer_preserves_authored_branches_and_private_plane_budgets() {
    use PropertyValue::{Bool, Enum, Float, Int};
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for qualifier keyer");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    let cases = [
        (false, vec![], 1, 0),
        (
            true,
            vec![
                ("matte_preview", Bool(true)),
                ("blur_radius", Float(11.125)),
            ],
            8,
            2,
        ),
        (
            false,
            vec![
                ("matte_preview", Bool(true)),
                ("post_filter", Float(0.75)),
                ("pre_filter", Float(0.65)),
            ],
            2,
            1,
        ),
        (
            false,
            vec![
                ("mode", Enum("three_dimensional".into())),
                ("three_d_tolerance", Float(0.45)),
                ("matte_preview", Bool(true)),
                ("morph_operation", Enum("grow".into())),
                ("morph_shape", Enum("diamond".into())),
                ("morph_radius", Float(1.5)),
                ("morph_iterations", Int(2)),
                ("garbage_matte_shape", Enum("rectangle".into())),
                ("garbage_matte_rotation", Float(-35.)),
            ],
            6,
            3,
        ),
        (
            false,
            vec![
                ("invert", Bool(false)),
                ("use_hue", Bool(false)),
                ("pre_filter", Float(0.35)),
                ("clean_black", Float(0.1)),
                ("clean_white", Float(0.2)),
                ("black_clip", Float(23.)),
                ("white_clip", Float(91.)),
                ("blur_radius", Float(2000.)),
                ("in_out_ratio", Float(-12.)),
                ("morph_operation", Enum("opening".into())),
                ("morph_radius", Float(8.)),
                ("morph_iterations", Int(4)),
                ("denoise_radius", Int(4)),
                ("shadow", Float(0.9)),
                ("midtone", Float(1.1)),
                ("highlight", Float(0.6)),
                ("post_filter", Float(0.85)),
                ("garbage_matte_shape", Enum("ellipse".into())),
                ("garbage_matte_rotation", Float(89.)),
                ("garbage_matte_softness", Float(0.12)),
            ],
            25,
            3,
        ),
    ];
    for (stage_a, controls, draws, planes) in cases {
        let mut effect = EffectNode::with_defaults(EffectType::Qualifier);
        if stage_a {
            let filters = ["pre_filter", "post_filter"]
                .map(|name| EffectType::Qualifier.parameter_id(name).unwrap());
            let original = std::mem::take(&mut effect.properties);
            for (_, p) in original.iter() {
                if !filters.contains(p.descriptor.parameter_id()) {
                    effect.properties.upsert(p.clone());
                }
            }
        }
        assert_eq!(
            effect.properties.iter().count(),
            if stage_a { 39 } else { 41 }
        );
        for (name, value) in controls {
            effect
                .set_static_value_by_parameter(
                    &EffectType::Qualifier.parameter_id(name).unwrap(),
                    value,
                )
                .unwrap();
        }
        let graph = compile_clip_effect_graph(
            &[effect],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(137, 63),
            &graph,
            draws,
            true,
            |plan| {
                let extra = if planes == 0 {
                    0
                } else {
                    4 * (planes * 4096 * 2160 + (3 - planes)) + 16 * u64::from(draws)
                };
                assert_eq!(plan.spatial_passes, draws);
                assert_eq!(plan.point_stages, 0);
                assert_eq!(plan.scratch_bytes, 512 + extra);
            },
        );
    }
}
