use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, lower_effect_graph_to_gpu_plan, EffectFloatFrameView,
    EffectType, EffectValueFormat, EffectWorkingPrecision, HslGrade,
};

#[test]
fn hsl_occupies_one_fused_slot_and_leaves_coverage_untouched() {
    let op = EffectGpuPointOp::HueSaturationLightness {
        grade: HslGrade::new(-75.0, 1.5, -0.25).unwrap(),
    };
    let mut ops = vec![op.clone(); MAX_FUSED_GPU_EFFECT_OPS];
    let packed = effect_uniforms_for_ops(&ops, None).unwrap();
    assert!(packed.iter().all(
        |uniform| uniform.header == [69, 0, 0, 0] && uniform.params == [-1.25, 1.5, -0.25, 0.0]
    ));
    assert_eq!(point_coverage::uncovered_operations(&ops), 0);
    ops.push(op);
    assert!(matches!(
        effect_uniforms_for_ops(&ops, None),
        Err(GpuCompositeError::PointOperationLimit { requested }) if requested == ops.len()
    ));
}

#[test]
fn gpu_hsl_matches_authored_cpu_graph_before_blending() {
    let gpu = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("HSL parity requires GPU hardware");
    assert!(matches!(
        gpu.adapter.get_info().device_type,
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
    ));
    let context = PointParityContext::new(gpu);
    let (width, height) = (64, 4);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let alpha = ColorFrameAlpha::StraightCoverage;
    let space = WorkingColorSpace::LinearRec709;
    let mut data = color_space_transform_test_pixels(width, height);
    data[..12].copy_from_slice(&[
        [5.0, -3.0, 1.5, 0.0],
        [4.0, -0.25, 0.25, f32::EPSILON],
        [0.0, 0.0, 0.0, 1.0],
        [2.0, 2.0, 2.0, 0.5],
        [-3.0, -3.0, -3.0, 0.25],
        [3.0, -1.0, 3.0, 1.0],
        [-1.0, 3.0, 3.0, 0.75],
        [3.0, 3.0, -1.0, 1.0],
        [1.0, 1.0 + f32::EPSILON, 1.0, 1.0],
        [1.0, 1.0 + 2.0 * f32::EPSILON, 1.0, 1.0],
        [16.0, -8.0, -7.999, 0.75],
        [16.0, -7.999, -8.0, 1.0],
    ]);
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        alpha,
        color_space: space,
        data,
    });
    let input = &frame.rgba_f32().data;
    let mut peak = 0.0_f32;
    for (hue, saturation, lightness, invert) in [
        (-180.0, 1.0, 0.0, false),
        (180.0, 2.0, 1.0, false),
        (0.0, 0.0, -1.0, false),
        (59.875, 1.0, 0.0, false),
        (-137.25, 1.8, 0.25, true),
    ] {
        let kind = EffectType::HueSaturationLightness;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        for (name, value) in [
            ("hue", hue),
            ("saturation", saturation),
            ("lightness", lightness),
        ] {
            effect
                .set_static_value_by_parameter(
                    &kind.parameter_id(name).unwrap(),
                    PropertyValue::Float(value),
                )
                .unwrap();
        }
        let mut effects = vec![effect];
        // RGB inversion and additive lightness do not commute.
        if invert {
            effects.push(instantiate_effect_node(EffectType::Invert).unwrap());
        }
        let graph = compile_clip_effect_graph(&effects, &[], TimelineTime::ZERO, space).unwrap();
        let plan = lower_effect_graph_to_gpu_plan(&graph).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::PointOps { operations, .. }] = pipeline.stages() else {
            panic!("HSL must fit a single point stage")
        };
        assert_eq!(operations.as_slice(), plan.operations());
        assert_eq!(operations.len(), effects.len());
        assert!(matches!(
            operations[0],
            EffectGpuPointOp::HueSaturationLightness { .. }
        ));
        assert!(effect_plan_preserves_full_coverage(Some(&plan)));
        let expected = apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(width, height),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    alpha,
                ),
                sampling,
                input,
            ),
            &graph,
            0,
        )
        .unwrap();
        assert!(max_spatial_float_error(expected.pixels(), input) > 0.1);
        let actual = super::point_parity::readback(&context, &frame, &plan);
        assert_eq!(actual[0], input[0]);
        if hue == -180.0 {
            // The ordinary parity tolerance would hide a changed hue cutoff.
            assert_eq!(actual[8], input[8]);
            assert_ne!(actual[9], input[9]);
            assert_eq!(actual[9], expected.pixels()[9]);
        }
        assert!(actual.iter().zip(input).all(|(a, b)| a[3] == b[3]));
        assert_spatial_chain_matches(expected.pixels(), &actual);
        peak = peak.max(max_spatial_float_error(expected.pixels(), &actual));
    }
    eprintln!("HSL peak absolute RGBA error {peak:e}");
}
