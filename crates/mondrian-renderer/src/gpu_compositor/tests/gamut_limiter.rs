use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph,
    lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectNode, EffectNodeExt,
    EffectType, EffectValueFormat, EffectWorkingPrecision, GamutLimiterGamma, GamutLimiterGamut,
};

#[test]
fn spatial_chain_gamut_limiter_executes_every_transfer_in_authored_graphs() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required for gamut limiter");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );

    let compositor = GpuFrameCompositor::new(&context.device).expect("GPU compositor");
    let spaces = [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::AcesCg,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65,
    ];
    for (index, gamma) in GamutLimiterGamma::ALL.into_iter().enumerate() {
        let space = spaces[index % spaces.len()];
        // Exercise all four ordered conversions, D60/D65 adaptation and clipping.
        compare(
            &context,
            &compositor,
            space,
            GamutLimiterGamut::AcesAp0,
            gamma,
            GamutLimiterGamut::Rec709,
        );
    }
    // Isolated primaries exercise cancellation at the transfer knees.
    for gamma in [
        GamutLimiterGamma::Gamma22,
        GamutLimiterGamma::Gamma24,
        GamutLimiterGamma::Gamma25,
        GamutLimiterGamma::Gamma26,
        GamutLimiterGamma::St2084,
    ] {
        compare(
            &context,
            &compositor,
            spaces[0],
            GamutLimiterGamut::Timeline,
            gamma,
            GamutLimiterGamut::P3D65,
        );
    }
    compare(
        &context,
        &compositor,
        spaces[3],
        GamutLimiterGamut::ALL[9],
        GamutLimiterGamma::Rec709,
        GamutLimiterGamut::ALL[10],
    );
    for gamut in GamutLimiterGamut::ALL {
        compare(
            &context,
            &compositor,
            spaces[1],
            gamut,
            GamutLimiterGamma::Linear,
            GamutLimiterGamut::Timeline,
        );
    }
    // Extended log codes can produce opposing terms many orders larger
    // than the surviving light in a neighbouring channel.
    for gamma in &GamutLimiterGamma::ALL[8..] {
        compare(
            &context,
            &compositor,
            spaces[2],
            GamutLimiterGamut::P3D65,
            *gamma,
            GamutLimiterGamut::P3Dci,
        );
    }
    for gamma in [GamutLimiterGamma::Rec2100Hlg, GamutLimiterGamma::St2084] {
        compare(
            &context,
            &compositor,
            spaces[2],
            GamutLimiterGamut::Timeline,
            gamma,
            GamutLimiterGamut::Rec2020,
        );
        compare(
            &context,
            &compositor,
            spaces[3],
            GamutLimiterGamut::Rec709,
            gamma,
            GamutLimiterGamut::Rec2020,
        );
    }
}

fn compare(
    context: &crate::GpuContext,
    compositor: &GpuFrameCompositor,
    space: WorkingColorSpace,
    current: GamutLimiterGamut,
    gamma: GamutLimiterGamma,
    limiting: GamutLimiterGamut,
) {
    let mut node = EffectNode::with_defaults(EffectType::GamutCompression);
    for (parameter, key) in [
        ("current_gamut", current.as_key()),
        ("current_gamma", gamma.as_key()),
        ("limiting_gamut", limiting.as_key()),
    ] {
        node.set_static_value_by_parameter(
            &EffectType::GamutCompression.parameter_id(parameter).unwrap(),
            PropertyValue::Enum(key.to_owned()),
        )
        .unwrap();
    }
    let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, space).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(dci.spatial_passes, 1);
    assert_eq!(dci.point_stages, 0);
    assert_eq!(dci.scratch_texture_request(), 0);
    assert_eq!(dci.scratch_bytes, 208);

    let (width, height) = (16, 32);
    let mut pixels = spatial_test_pixels(width, 8);
    pixels[..10].copy_from_slice(&[
        [3.0, 0.0, -0.2, 0.0],
        [2.5, -0.125, 1.25, 0.25],
        [0.04045, 0.081, 0.5, 0.75],
        [0.155_251_15, 0.027_406_68, 0.149_658_2, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0 / 65535.0],
        [0.0, 0.0, 1.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0, 1.0],
        [0.0001, 0.01, 0.05, 0.5],
    ]);
    for knee in [
        0f32,
        1e-6,
        0.001,
        0.027_406_68,
        0.04045,
        0.081,
        0.149_657_83,
        0.155_251_15,
        0.18,
        0.5,
        0.8,
        0.9,
        1.,
        1.25,
        2.5,
        -0.125,
    ] {
        for x in [knee.next_down(), knee, knee.next_up()] {
            pixels.extend([
                [x, 0., 0., 1.],
                [0., x, 0., 1.],
                [0., 0., x, 1.],
                [x, x, 0., 1.],
                [x, 0., x, 1.],
                [0., x, x, 1.],
                [x, x, x, 1.],
                [x, 0.25, 0.75, 1.],
            ]);
        }
    }
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let cpu = apply_compiled_effect_graph_rgba_f32(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(width, height),
            format,
            sampling,
            &pixels,
        ),
        &graph,
        0,
    )
    .unwrap();
    let expected: Vec<_> = cpu
        .pixels()
        .iter()
        .map(|&pixel| mondrian_effects::blend_rgba_f32_pixel([0.; 4], pixel, 1., BlendMode::Normal))
        .collect();
    assert!(max_spatial_float_error(&expected[1..], &pixels[1..]) > 0.1);
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        color_space: space,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: pixels,
    });
    let (actual, diagnostics) = readback_spatial_test_using_compositor(
        context,
        compositor,
        &[GpuCompositeSpatialLayer {
            layer: spatial_test_layer(&frame),
            spatial_plan: Some(&pipeline),
        }],
        width,
        height,
        space,
    );
    assert_eq!(diagnostics.spatial_effect_passes, 1);
    assert_eq!(diagnostics.cpu_fallback_composites, 0);
    let peak = max_spatial_float_error(&expected, &actual);
    eprintln!("gamut_limiter {space:?} {current:?} {gamma:?} {limiting:?}: {peak:e}");
    assert_spatial_chain_matches(&expected, &actual);
}
