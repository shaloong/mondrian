use super::*;
use mondrian_effects::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    EffectRenderOp, EffectType, PlasmaGrade, PlasmaParameters,
};

#[test]
fn spatial_chain_plasma_clock_keeps_signed_and_distant_subframes_on_gpu() {
    use mondrian_core::{PropertyValue, TimelineTime};
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for plasma clock");
    let mut node = instantiate_effect_node(EffectType::Plasma).unwrap();
    let speed_id = EffectType::Plasma.parameter_id("phase_speed").unwrap();
    let far = 1_i64 << 60;
    for (numerator, speed, expected) in [
        (far + 3, 0.125, 3. / 32.),
        (-far - 3, 0.125, 29. / 32.),
        (far + 3, -0.125, 29. / 32.),
        (far + 3, 0., 0.),
    ] {
        node.set_static_value_by_parameter(&speed_id, PropertyValue::Double(speed))
            .unwrap();
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(&node),
            &[],
            TimelineTime::new(numerator, 4).unwrap(),
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let expected =
            PlasmaGrade::new(PlasmaParameters { phase: expected, ..Default::default() }).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [mondrian_effects::EffectGpuStage::Spatial {
            pass: mondrian_effects::EffectGpuSpatialPass::Plasma { controls, .. },
            ..
        }] = pipeline.stages()
        else {
            panic!("expected one clocked plasma pass")
        };
        assert_eq!(controls.as_ref(), &expected.gpu_controls());
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(67, 35),
            &graph,
            1,
            true,
            |plan| {
                assert_eq!(plan.point_stages, 0);
                assert_eq!(plan.scratch_bytes, 300_384);
            },
        );
    }
}

#[test]
fn spatial_chain_plasma_fixed_aperture_keeps_coverage_and_no_cpu_fallback() {
    use mondrian_core::{PropertyValue, TimelineTime};
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for plasma aperture");
    let mut node = instantiate_effect_node(EffectType::Plasma).unwrap();
    for (key, value) in [
        ("fixed_aperture", PropertyValue::Bool(true)),
        ("aperture_width", PropertyValue::Int(27)),
        ("aperture_height", PropertyValue::Int(20)),
        ("pixel_aspect", PropertyValue::Double(1.5)),
    ] {
        node.set_static_value_by_parameter(&EffectType::Plasma.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    let graph = compile_clip_effect_graph(
        &[node],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    super::spatial_parity::compare_compiled(
        &context,
        EffectFrameExtent::new(67, 35),
        &graph,
        1,
        true,
        |plan| {
            assert_eq!(plan.point_stages, 0);
            assert_eq!(plan.scratch_bytes, 300_384);
        },
    );
}

#[test]
fn spatial_chain_plasma_authors_coverage_on_a_transparent_layer_and_matches_cpu() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for plasma parity");
    let space = WorkingColorSpace::LinearRec709;
    let node = instantiate_effect_node(EffectType::Plasma).unwrap();
    let graph =
        compile_clip_effect_graph(&[node], &[], mondrian_core::TimelineTime::ZERO, space).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let (width, height) = (367, 197);
    use mondrian_core::{ImageSampling, Rational, SampleAspectRatio};
    assert!(pipeline.requires_image_sampling());
    assert!(crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, width, height).is_err());
    let anamorphic = ImageSampling::new(
        SampleAspectRatio::new(3, 2).unwrap(),
        [Rational::new(1, 2), Rational::new(1, 1)],
    )
    .unwrap();
    for (sampling, ratio) in [(ImageSampling::UNIT_SQUARE, 1usize), (anamorphic, 3)] {
        let pipeline = pipeline.with_image_sampling(sampling);
        let mut pixels = vec![[8., -2., 3., 0.]; (width * height) as usize];
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            color_space: space,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            data: pixels.clone(),
        });
        let (actual, diagnostics) = readback_spatial_test_composite_with_diagnostics(
            &context,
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
        assert!(actual.iter().any(|p| p[3] > 0.9));
        assert!(actual.iter().any(|p| p[3] < 1e-5));
        // A 3:1 physical footprint shares the center of every third sample
        // in the full-resolution square-pixel oracle.
        let mut reference = vec![[0.; 4]; pixels.len() * ratio];
        mondrian_effects::plasma_frame_f32(
            width as usize * ratio,
            height as usize,
            &PlasmaGrade::default(),
            &mut reference,
        )
        .unwrap();
        for (pixel, samples) in pixels.iter_mut().zip(reference.chunks_exact(ratio)) {
            *pixel = samples[ratio / 2];
        }
        for pixel in &mut pixels {
            *pixel = mondrian_effects::blend_rgba_f32_pixel([0.; 4], *pixel, 1., BlendMode::Normal);
        }
        eprintln!(
            "plasma transparent: {:e}",
            max_spatial_float_error(&pixels, &actual)
        );
        assert_spatial_chain_matches(&pixels, &actual);
    }
    for operation in 0..=4 {
        let mut params = PlasmaParameters {
            operation,
            depth: i64::from(operation),
            scale: 0.05,
            phase: -0.375,
            ..Default::default()
        };
        for (i, c) in params.circles.iter_mut().enumerate() {
            c.profile = i as u8 + 1;
            c.scale = [0.05, 0.1, 1., 8.][i];
            c.weight = [0.75, 1., 0.125, 0.5][i];
        }
        let grade = PlasmaGrade::new(params).unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(127, 61),
            EffectRenderOp::Plasma { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 300_384);
            },
        );
    }
}
