use super::*;
use mondrian_core::{Color, PropertyValue, TimelineTime};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, CompiledEffectGraph, EffectFloatFrameView, EffectType,
    EffectValueFormat, EffectWorkingPrecision, THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS,
};

enum Case {
    Primary,
    Point,
    Edge,
    Refined,
}

fn authored(case: Case) -> std::sync::Arc<CompiledEffectGraph> {
    let kind = EffectType::ColorWheel;
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    if matches!(case, Case::Primary) {
        for key in THREE_WAY_COLOR_STAGE_B_PARAMETER_IDS {
            node.properties.remove_property(&kind.property_path(key)).unwrap();
        }
    }
    let mut set = |key: &str, v| {
        node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), v).unwrap()
    };
    for (key, value) in [
        ("master_hue_angle", 71.),
        ("master_saturation", 29.),
        ("output_black_level", 36.),
        ("midtone_hue_angle", -22.),
        ("shadow_balance_magnitude", 30.),
        ("shadow_balance_gain", 32.),
        ("highlight_balance_angle", 311.),
        ("highlight_balance_magnitude", 16.),
        ("midtone_balance_angle", 52.),
        ("midtone_balance_magnitude", 12.),
        ("highlight_saturation", 151.),
    ] {
        set(key, PropertyValue::Float(value));
    }
    match case {
        Case::Primary => {
            set("input_gray_level", PropertyValue::Float(1.5));
            for (key, [r, g, b]) in [
                ("input_black_picker", [0.03, 0.12, 0.04]),
                ("input_white_picker", [0.94, 0.86, 0.98]),
                ("black_balance", [0.06, 0.04, 0.01]),
                ("gray_balance", [0.28, 0.32, 0.18]),
                ("white_balance", [0.95, 0.98, 0.90]),
            ] {
                set(key, PropertyValue::Color(Color { r, g, b, a: 1. }));
            }
        }
        Case::Point => {
            // A non-empty hard range with exactly representable boundary samples.
            set("saturation_start_threshold", PropertyValue::Float(50.));
            set("luminance_start_threshold", PropertyValue::Float(20.));
            set("hue_end_threshold", PropertyValue::Float(90.));
        }
        Case::Edge | Case::Refined => {
            for (key, value) in [
                ("hue_start_threshold", 79.),
                ("hue_end_threshold", 19.),
                ("hue_start_softness", 21.),
                ("hue_end_softness", 40.),
                ("saturation_start_threshold", 72.),
                ("saturation_end_threshold", 21.),
                ("saturation_start_softness", 14.),
                ("luminance_start_threshold", 22.),
                ("edge_thinning", 85.),
            ] {
                set(key, PropertyValue::Float(value));
            }
            let mode = if matches!(case, Case::Refined) {
                set("soften", PropertyValue::Float(50.));
                "invert_mask"
            } else {
                "invert_limit_color"
            };
            set("invert", PropertyValue::Enum(mode.into()));
        }
    }
    compile_clip_effect_graph(
        &[node],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap()
}

#[test]
fn three_way_color_chain_rejects_oversized_mask_storage() {
    use crate::spatial_driver::{gpu_spatial_chain_plan, GpuSpatialChainBlocker};
    let pipeline = lower_effect_graph_to_gpu_pipeline(&authored(Case::Refined)).unwrap();
    let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(plan.spatial_passes, 4);
    assert_eq!(plan.scratch_bytes, 70_780_160);
    assert_eq!(plan.scratch_texture_request(), 0);
    assert!(matches!(gpu_spatial_chain_plan(&pipeline,4096,4096),
        Err(GpuSpatialChainBlocker::ScratchBudgetExceeded{required_bytes,..})
            if required_bytes==4096*4096*(2*16+2*4)+1280));
}

#[test]
fn spatial_chain_three_way_color_matches_raw_and_composited_authored_graphs() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for three-way grading");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = crate::spatial_pass_gpu::EffectSpatialGpu::new(&context.device);
    for (case, width, height, draws, halo, bytes) in [
        (Case::Primary, 47, 53, 1, 0, 320),
        (Case::Point, 151, 53, 1, 0, 320),
        (Case::Edge, 53, 79, 2, 1, 35_390_080),
        (Case::Refined, 4097, 13, 4, 51, 70_780_160),
        (Case::Refined, 1, 179, 4, 51, 70_780_160),
    ] {
        let graph = authored(case);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected one complete three-way GPU stage")
        };
        let EffectGpuSpatialPass::ThreeWayColor { grade } = pass else {
            panic!("expected the three-way color kernel")
        };
        assert_eq!((pass.horizontal_halo(), pass.vertical_halo()), (halo, halo));
        let extent = EffectFrameExtent::new(width, height);
        let mut pixels = spatial_test_pixels(width, height);
        for (i, p) in pixels.iter_mut().enumerate() {
            p[0] = (i % 87) as f32 / 31. - 0.7;
            p[2] = (i % 37) as f32 / 13. - 1.;
            p[3] = [0., -0.1, 1e-22, 0., 1. / 65535., 0.5, 1.][i % 7];
        }
        pixels[..8].copy_from_slice(&[
            [f32::NAN, 1., 1., 1.],
            [1., 1., 1., f32::INFINITY],
            [1., 0., 1., 1e-12],
            [1., 1., 1., 1.],
            [1., 0.5, 0.5, 1.],
            [0.4, 0.2, 0.2, 1.],
            [1., 0., 0., f32::from_bits(1)],
            [1., 0., 0.6, 1.],
        ]);
        // Graph input admission rejects non-finite samples. Test those
        // values directly at the two kernels, then exercise the compiled
        // graph with valid coverage and the same high dynamic range.
        let mut expected = pixels.clone();
        mondrian_effects::apply_three_way_color_rgba_f32_controlled(
            &mut expected,
            width as usize,
            height as usize,
            grade,
            &mut || Ok::<_, std::convert::Infallible>(()),
        )
        .unwrap();
        let raw =
            readback_spatial_stage(&context, &executor, &pixels, width, height, pass.clone(), 0);
        assert_eq!(raw.len(), pixels.len());
        let mut peak = 0.0_f32;
        for (i, ((input, cpu), gpu)) in pixels.iter().zip(&expected).zip(&raw).enumerate() {
            assert_eq!(gpu[3].to_bits(), input[3].to_bits(), "alpha at {i}");
            if input[3] <= 0. || input.iter().any(|v| !v.is_finite()) {
                assert_eq!(cpu.map(f32::to_bits), input.map(f32::to_bits));
                assert_eq!(gpu.map(f32::to_bits), input.map(f32::to_bits));
            } else {
                for c in 0..3 {
                    let diff = (cpu[c] - gpu[c]).abs();
                    assert!(
                        diff <= 1e-4,
                        "pixel {i} channel {c} input {input:?} CPU {cpu:?} GPU {gpu:?}"
                    );
                    peak = peak.max(diff);
                }
            }
        }
        eprintln!("three-way raw {width}x{height} peak {peak:e}");
        for p in &mut pixels {
            if p[3] < 0. || p.iter().any(|v| !v.is_finite()) {
                *p = [-0.5, 2., 0.25, 0.];
            }
        }
        let expected = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                extent,
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &pixels,
            ),
            &graph,
            0,
        )
        .unwrap();
        let raw =
            readback_spatial_stage(&context, &executor, &pixels, width, height, pass.clone(), 0);
        assert_spatial_chain_matches(expected.pixels(), &raw);
        super::spatial_parity::compare_compiled(&context, extent, &graph, draws, true, |plan| {
            assert_eq!(plan.spatial_passes, draws);
            assert_eq!(plan.scratch_bytes, bytes);
        });
    }
}
