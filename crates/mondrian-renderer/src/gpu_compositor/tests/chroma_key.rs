use super::*;
use mondrian_core::{Color, PropertyValue, TimelineTime};
use mondrian_effects::{
    compile_clip_effect_graph, compile_reference_render_graph, instantiate_effect_node,
    EffectColorDomainContract, EffectGraphBuilderState, EffectRenderOp, EffectType, InvertChannels,
    PreparedChromaKey,
};

#[test]
fn spatial_chain_chroma_key_maps_authored_controls_and_legacy_mask_polarity() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for chroma key");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
    ));
    let neutral = Color::from_hex(0x808080);
    for (level, w, h, cutoff) in [
        ("none", 37, 23, 12.),
        ("low", 1, 173, 0.),
        ("high", 4097, 5, 14.),
        // At full cutoff every covered pixel is selected. Transparent
        // neighbours still have zero selection, so feathering the mask
        // leaves some coverage at those boundaries after inversion.
        ("none", 81, 39, 255.),
        ("high", 81, 39, 255.),
    ] {
        let mut effect = instantiate_effect_node(EffectType::ChromaKey).unwrap();
        for (name, value) in [
            ("key_color", PropertyValue::Color(neutral)),
            ("similarity", PropertyValue::Float(0.15)),
            ("blend", PropertyValue::Float(0.2)),
            ("threshold", PropertyValue::Float(62.5)),
            ("cutoff", PropertyValue::Float(cutoff)),
            ("smoothing", PropertyValue::Enum(level.into())),
        ] {
            effect
                .set_static_value_by_parameter(
                    &EffectType::ChromaKey.parameter_id(name).unwrap(),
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
        let draws = if level == "none" { 1 } else { 8 };
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(w, h),
            &graph,
            draws,
            cutoff != 255. || level != "none",
            |plan| {
                let bytes = if draws == 1 {
                    48
                } else {
                    48 + 4096 * 2160 * 16
                        + 6 * 80
                        + std::mem::size_of::<GpuCompositeUniforms>() as u64
                };
                assert_eq!(plan.scratch_bytes, bytes);
                assert_eq!(plan.spatial_passes, draws);
            },
        );
    }

    for invert in [false, true] {
        let mut builder = EffectGraphBuilderState::new();
        let point = EffectRenderOp::Invert {
            channels: InvertChannels::Rgb,
            blend_with_original: 0.,
        };
        let input = builder.append_unary(point.clone());
        let keyer = PreparedChromaKey::new(neutral, 0.1, 0.25).unwrap();
        let mask = builder.append_unary_in_domain(
            EffectRenderOp::ChromaKey { keyer },
            EffectColorDomainContract {
                input: EffectColorDomain::SceneLinearRgb,
                output: EffectColorDomain::AlphaMask,
            },
        );
        let output = builder.add_mask(input, mask, invert, mondrian_effects::MaskOp::Add);
        builder.set_current_output(output);
        builder.append_unary(point);
        let graph = compile_reference_render_graph(builder.finish()).unwrap();
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(131, 79),
            &graph,
            1,
            true,
            |plan| {
                assert_eq!(plan.point_stages, 2);
                assert_eq!(plan.spatial_passes, 1);
            },
        );
    }
}
