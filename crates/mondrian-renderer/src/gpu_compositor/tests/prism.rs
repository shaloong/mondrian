use super::*;
use mondrian_core::{PropertyValue, TimelineTime};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, CompiledEffectGraph, EffectFloatFrameView, EffectType,
    EffectValueFormat, EffectWorkingPrecision, PrismBlurGrade,
};

fn authored(pass: &EffectGpuSpatialPass) -> std::sync::Arc<CompiledEffectGraph> {
    let graph = match pass {
        EffectGpuSpatialPass::ChromaticAberration { amount } => {
            let mut builder = mondrian_effects::EffectGraphBuilderState::new();
            builder.append_unary(mondrian_effects::EffectRenderOp::ChromaticAberration {
                amount: *amount,
            });
            mondrian_effects::compile_reference_render_graph(builder.finish()).unwrap()
        }
        EffectGpuSpatialPass::PrismBlur { grade } => {
            let kind = EffectType::ChromaticAberration;
            let mut node = instantiate_effect_node(kind.clone()).unwrap();
            node.set_static_value_by_parameter(
                &kind.parameter_id("position").unwrap(),
                PropertyValue::Vec2(glam::Vec2::from_array(grade.position())),
            )
            .unwrap();
            for (key, value) in [
                ("blur_strength", grade.blur_strength()),
                ("aberration_distance", grade.aberration_distance()),
                ("aberration_strength", grade.aberration_strength()),
                ("vignette_size", grade.vignette_size()),
                ("vignette_sharpness", grade.vignette_sharpness()),
            ] {
                node.set_static_value_by_parameter(
                    &kind.parameter_id(key).unwrap(),
                    PropertyValue::Float(value),
                )
                .unwrap();
            }
            compile_clip_effect_graph(
                &[node],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
        }
        _ => unreachable!(),
    };
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    assert!(
        matches!(pipeline.stages(), [EffectGpuStage::Spatial {pass: actual,..}] if actual == pass)
    );
    graph
}

#[test]
fn prism_blur_budget_includes_both_axes_and_both_tap_packets() {
    use crate::spatial_driver::{gpu_spatial_chain_plan, GpuSpatialChainBlocker};
    let pass = EffectGpuSpatialPass::PrismBlur { grade: PrismBlurGrade::default() };
    let pipeline = lower_effect_graph_to_gpu_pipeline(&authored(&pass)).unwrap();
    let plan = gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(plan.spatial_passes, 3);
    assert_eq!(plan.scratch_texture_request(), 0);
    assert_eq!(plan.scratch_bytes, 141_557_760 + 150_328);
    assert!(matches!(gpu_spatial_chain_plan(&pipeline,4096,4096),
        Err(GpuSpatialChainBlocker::ScratchBudgetExceeded {required_bytes,..})
            if required_bytes == 3 * 4096 * 4096 * 16 + 24 * 8192 + 48 + 8 * 17));
}

#[test]
fn spatial_chain_prism_blur_and_radial_aberration_match_raw_and_composited_graphs() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for prism blur");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = crate::spatial_pass_gpu::EffectSpatialGpu::new(&context.device);
    let prism = |blur, distance, vignette| EffectGpuSpatialPass::PrismBlur {
        grade: PrismBlurGrade::new([0.07, 0.89], blur, distance, 1., vignette, 16.).unwrap(),
    };
    for (pass, width, height, draws, bytes) in [
        (
            EffectGpuSpatialPass::ChromaticAberration { amount: 0.73 },
            4097,
            11,
            1,
            16,
        ),
        (
            EffectGpuSpatialPass::ChromaticAberration { amount: 1. },
            53,
            37,
            1,
            16,
        ),
        (
            EffectGpuSpatialPass::PrismBlur { grade: PrismBlurGrade::default() },
            81,
            59,
            3,
            141_557_760 + 150_328,
        ),
        (prism(0., 0.25, 0.), 4097, 13, 1, 150_160),
        (prism(0., 0.25, 0.), 65, 61, 1, 150_160),
        (prism(0., 0.25, 0.8), 65, 61, 1, 150_160),
        (prism(0., 0., 1.), 83, 57, 1, 16),
        (prism(1., 0., 0.), 1, 143, 2, 141_557_760 + 616),
        (prism(1., 0.25, 0.7), 73, 51, 3, 141_557_760 + 150_776),
    ] {
        let graph = authored(&pass);
        let extent = EffectFrameExtent::new(width, height);
        let mut pixels = spatial_test_pixels(width, height);
        for (i, p) in pixels.iter_mut().enumerate() {
            p[0] = (i % 87) as f32 / 31. - 0.7;
            p[2] = (i % 37) as f32 / 13. - 1.;
            p[3] = [0., 0., 1e-22, 0., 1. / 65535., 0.5, 1.][i % 7];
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
        let planes = if draws == 1 { 0 } else { 2 };
        let raw = readback_spatial_stage(
            &context,
            &executor,
            &pixels,
            width,
            height,
            pass.clone(),
            planes,
        );
        let error = max_spatial_float_error(expected.pixels(), &raw);
        eprintln!("raw {width}x{height} {pass:?} peak {error:e}");
        assert_spatial_chain_matches(expected.pixels(), &raw);
        super::spatial_parity::compare_compiled(&context, extent, &graph, draws, true, |plan| {
            assert_eq!(plan.spatial_passes, draws);
            assert_eq!(plan.scratch_bytes, bytes);
        });
    }
}
