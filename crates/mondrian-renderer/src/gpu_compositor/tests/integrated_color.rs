use super::*;
use mondrian_core::{Color, PropertyValue, TimelineTime};
use mondrian_effects::{
    compile_clip_effect_graph, lower_effect_graph_to_gpu_pipeline, EffectNode, EffectNodeExt,
    EffectType, INTEGRATED_COLOR_PARAMETER_IDS,
};

enum Grade {
    Basic,
    Creative,
    Selective,
}

fn authored(grade: Grade) -> EffectNode {
    let kind = EffectType::IntegratedColor;
    let mut node = EffectNode::with_defaults(kind.clone());
    let mut set = |parameter: &str, value| {
        node.set_static_value_by_parameter(&kind.parameter_id(parameter).unwrap(), value)
            .unwrap();
    };
    set("high_dynamic_range", PropertyValue::Bool(true));
    set("basic_hdr_white", PropertyValue::Float(250.));
    set("exposure", PropertyValue::Float(0.75));
    set("hdr_specular", PropertyValue::Float(21.));
    set("shadows", PropertyValue::Float(-18.));
    if matches!(grade, Grade::Creative | Grade::Selective) {
        set("look", PropertyValue::Enum("cool_film".into()));
        set("creative_sharpen", PropertyValue::Float(32.));
        set("faded_film", PropertyValue::Float(15.));
    }
    if matches!(grade, Grade::Selective) {
        set(
            "hsl_set_color",
            PropertyValue::Color(Color { r: 0.3, g: 0.5, b: 0.65, a: 0.5 }),
        );
        set("hsl_invert_mask", PropertyValue::Bool(true));
        set("hsl_correction_sharpen", PropertyValue::Float(29.));
        set("hsl_correction_contrast", PropertyValue::Float(15.));
        set("hsl_denoise", PropertyValue::Float(55.));
        set("hsl_blur", PropertyValue::Float(1000.));
        set("vignette_amount", PropertyValue::Float(-2.));
    }
    node
}

#[test]
fn spatial_chain_integrated_color_face_priority_meters_the_actual_stage_input() {
    use mondrian_effects::{
        EffectExecutionSession, EffectFloatFrameView, EffectFrameExtent, EffectProcessorControl,
        EffectValueFormat, EffectWorkingPrecision,
    };
    let context = physical_context();
    let compositor = GpuFrameCompositor::new(&context.device).unwrap();
    let space = WorkingColorSpace::LinearRec709;
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let kind = EffectType::IntegratedColor;
    let run = |pixels: &[[f32; 4]], width: u32, enabled: bool| {
        let height = pixels.len() as u32 / width;
        let mut node = EffectNode::with_defaults(kind.clone());
        for (key, value) in [
            ("auto_balance", PropertyValue::Bool(true)),
            ("auto_balance_strength", PropertyValue::Float(80.)),
            ("face_detection", PropertyValue::Bool(enabled)),
        ] {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, space).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let budget = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
        assert_eq!(budget.spatial_passes, if enabled { 47 } else { 3 });
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: pixels.to_vec(),
        });
        let layer = spatial_test_layer(&frame);
        let (device, diagnostics) = readback_spatial_test_using_compositor(
            &context,
            &compositor,
            &[GpuCompositeSpatialLayer { layer, spatial_plan: Some(&pipeline) }],
            width,
            height,
            space,
        );
        assert_eq!(diagnostics.cpu_fallback_composites, 0);
        let input = EffectFloatFrameView::new(
            EffectFrameExtent::new(width, height),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            sampling,
            pixels,
        );
        let cpu = EffectExecutionSession::default()
            .apply_compiled_rgba_f32(input, &graph, 0, &mut EffectProcessorControl::uncancelled())
            .unwrap();
        assert_eq!(device.len(), pixels.len());
        assert_eq!(cpu.pixels().len(), pixels.len());
        let mut error = 0f32;
        for (a, b) in device.iter().zip(cpu.pixels()) {
            for c in 0..4 {
                assert!((a[c] - b[c]).abs() <= 1e-4, "GPU {a:?} CPU {b:?}");
                error = error.max((a[c] - b[c]).abs());
            }
        }
        eprintln!("face priority {enabled}, {width}x{height}, max error {error:e}");
        cpu.pixels().to_vec()
    };
    let portrait = crate::face_detection_gpu::tests::portrait();
    let base = run(&portrait, 512, false);
    let measured = run(&portrait, 512, true);
    assert!(base.iter().zip(&measured).any(|(a, b)| (a[1] - b[1]).abs() > 0.01));
    let ramp: Vec<_> =
        (0..99 * 57).map(|i| [0.24 + 0.003 * (i % 99) as f32, 0.4, 0.14, 1.]).collect();
    assert_eq!(run(&ramp, 99, true), run(&ramp, 99, false));
    assert_eq!(measured, run(&portrait, 512, true));
}

#[test]
fn spatial_chain_integrated_color_rejects_incomplete_grades_before_lowering() {
    for count in [15, 22] {
        let mut node = authored(Grade::Selective);
        for parameter in &INTEGRATED_COLOR_PARAMETER_IDS[count..] {
            let path = EffectType::IntegratedColor.property_path(parameter);
            assert!(node.properties.remove_property(&path).is_some());
        }
        let result = compile_clip_effect_graph(
            &[node],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        );
        assert!(matches!(
            result,
            Err(mondrian_effects::EffectGraphBuildError::InvalidAuthorState { reason, .. })
                if reason.contains("missing") && reason.contains("hsl_blur")
        ));
    }
}

#[test]
fn spatial_chain_integrated_color_allocates_only_the_active_stages() {
    let context = physical_context();
    compare_stage_budgets(&context);
    compare_expanded(&context, false);
    compare_expanded(&context, true);
}

fn physical_context() -> std::sync::Arc<crate::GpuContext> {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "{adapter:?}"
    );
    context
}

fn compare_stage_budgets(context: &crate::GpuContext) {
    for (grade, draws, bytes_per_pixel) in [
        (Grade::Basic, 1, 0),
        (Grade::Creative, 2, 16),
        (Grade::Selective, 7, 24),
    ] {
        let graph = compile_clip_effect_graph(
            &[authored(grade)],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        super::spatial_parity::compare_compiled(
            context,
            EffectFrameExtent::new(63, 39),
            &graph,
            draws,
            true,
            |dci| {
                assert_eq!(dci.point_stages, 0);
                assert_eq!(dci.scratch_bytes, 288 + bytes_per_pixel * 4096 * 2160);
            },
        );
    }
    let mut balanced = authored(Grade::Basic);
    balanced
        .set_static_value_by_parameter(
            &EffectType::IntegratedColor.parameter_id("auto_balance").unwrap(),
            PropertyValue::Bool(true),
        )
        .unwrap();
    balanced
        .set_static_value_by_parameter(
            &EffectType::IntegratedColor.parameter_id("auto_balance_strength").unwrap(),
            PropertyValue::Float(36.25),
        )
        .unwrap();
    let graph = compile_clip_effect_graph(
        &[balanced],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    super::spatial_parity::compare_compiled(
        context,
        EffectFrameExtent::new(127, 73),
        &graph,
        4,
        true,
        |plan| {
            assert_eq!(plan.spatial_passes, 4);
            assert_eq!(plan.point_stages, 0);
        },
    );
}

fn compare_expanded(context: &crate::GpuContext, with_curve: bool) {
    use mondrian_effects::{
        EffectExecutionSession, EffectFloatFrameView, EffectProcessorControl, EffectValueFormat,
        EffectWorkingPrecision,
    };
    let mut expand = EffectNode::with_defaults(EffectType::GrowBounds);
    expand
        .set_static_value_by_parameter(
            &EffectType::GrowBounds.parameter_id("pixels").unwrap(),
            PropertyValue::Float(3.0),
        )
        .unwrap();
    let space = WorkingColorSpace::LinearRec709;
    let mut node = authored(Grade::Selective);
    if with_curve {
        node.set_static_value_by_parameter(
            &EffectType::IntegratedColor.parameter_id("hue_vs_saturation").unwrap(),
            PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.7).unwrap()),
        )
        .unwrap();
    }
    let graph = compile_clip_effect_graph(&[expand, node], &[], TimelineTime::ZERO, space).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let (width, height) = (23, 15);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let pixels = vec![[0.4, 0.53, -0.075, 0.875]; (width * height) as usize];
    let input = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        sampling,
        &pixels,
    );
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        alpha: ColorFrameAlpha::StraightCoverage,
        color_space: space,
        data: pixels.clone(),
    });
    let bounds = graph.output_raster_bounds(input.extent()).unwrap();
    assert_eq!(bounds.origin(), [-3, -3]);
    let mut layer = spatial_test_layer(&frame);
    layer.transform[2] = 3.;
    layer.transform[5] = 3.;
    let (actual, diagnostics) = readback_spatial_test_composite_with_diagnostics(
        context,
        &[GpuCompositeSpatialLayer { layer, spatial_plan: Some(&pipeline) }],
        bounds.extent().width(),
        bounds.extent().height(),
        space,
    );
    let expected = EffectExecutionSession::default()
        .apply_compiled_rgba_f32(input, &graph, 0, &mut EffectProcessorControl::uncancelled())
        .unwrap();
    // Grow Bounds draws once. The fused grade draws seven times. A curve
    // splits the grade into two creative and six selective draws, with a
    // separately counted fused point stage in between.
    use mondrian_effects::{
        EffectGpuPointOp, EffectGpuSpatialPass as Pass, EffectGpuStage as Stage,
    };
    let [Stage::Spatial { pass: Pass::GrowBounds { .. }, .. }, grades @ ..] = pipeline.stages()
    else {
        panic!("the extent change must precede grading");
    };
    if with_curve {
        let [Stage::Spatial {
            pass: Pass::IntegratedColor { grade: creative }, ..
        }, Stage::PointOps { operations, .. }, Stage::Spatial {
            pass: Pass::IntegratedColor { grade: selective }, ..
        }] = grades
        else {
            panic!("expected a curve between creative and selective grades");
        };
        assert_eq!(creative.device_plan().draws(), 2);
        assert!(matches!(
            operations.as_slice(),
            [EffectGpuPointOp::ColorCurves { .. }]
        ));
        assert_eq!(selective.device_plan().draws(), 6);
        assert_eq!(diagnostics.spatial_effect_passes, 9);
        assert_eq!(diagnostics.spatial_point_stages, 1);
    } else {
        let [Stage::Spatial { pass: Pass::IntegratedColor { grade }, .. }] = grades else {
            panic!("neutral curves should leave one fused grade");
        };
        assert_eq!(grade.device_plan().draws(), 7);
        assert_eq!(diagnostics.spatial_effect_passes, 8);
        assert_eq!(diagnostics.spatial_point_stages, 0);
    }
    assert_eq!(diagnostics.cpu_fallback_composites, 0);
    assert_eq!(expected.extent(), bounds.extent());
    assert_eq!(actual[0], [0.; 4]);
    assert!(actual.iter().any(|p| p[3] == 0.875));
    assert_spatial_chain_matches(expected.pixels(), &actual);
}

#[test]
fn spatial_chain_integrated_color_hdr_wheels_share_curve_stage_on_physical_gpu() {
    use mondrian_effects::{
        EffectExecutionSession, EffectFloatFrameView, EffectGpuPointOp as Op,
        EffectGpuStage as Stage, EffectProcessorControl, EffectValueFormat, EffectWorkingPrecision,
    };
    let context = physical_context();
    let compositor = GpuFrameCompositor::new(&context.device).expect("GPU compositor");
    let mut node = EffectNode::with_defaults(EffectType::IntegratedColor);
    let wheel = |r, g, b| PropertyValue::Color(Color { r, g, b, a: 1. });
    for (key, value) in [
        ("exposure", PropertyValue::Float(0.15)),
        (
            "hue_vs_saturation",
            PropertyValue::Curve(mondrian_core::NormalizedCurve::flat(0.57).unwrap()),
        ),
        ("hdr_range", PropertyValue::Float(300.)),
        ("shadow_wheel", wheel(0.3, 0.7, 1.)),
        ("shadow_exposure", PropertyValue::Float(-0.5)),
        ("midtone_wheel", wheel(1., 0.25, 0.6)),
        ("midtone_exposure", PropertyValue::Float(0.4)),
        ("highlight_wheel", wheel(0.6, 1., 0.9)),
        ("highlight_exposure", PropertyValue::Float(0.7)),
        ("specular_wheel", wheel(1., 0.65, 0.1)),
        ("specular_exposure", PropertyValue::Float(-0.35)),
        ("hsl_correction_saturation", PropertyValue::Float(115.)),
        ("vignette_amount", PropertyValue::Float(-0.35)),
    ] {
        node.set_static_value_by_parameter(
            &EffectType::IntegratedColor.parameter_id(key).unwrap(),
            value,
        )
        .unwrap();
    }
    let (width, height) = (23, 7);
    let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
    let pixels: Vec<_> = (0..width * height)
        .map(|i| {
            let x = i % width;
            let y = i / width;
            let level = 0.01 * (2.0_f32).powf(0.46 * x as f32);
            match y {
                0 if x == 0 => [0.; 4],
                0 => [level, level, level, 1.],
                1 => [level * 0.8, -0.01, level, 0.5],
                _ => [level, level * (0.5 + 0.05 * y as f32), level * 0.35, 0.875],
            }
        })
        .collect();
    let input = EffectFloatFrameView::new(
        EffectFrameExtent::new(width, height),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        sampling,
        &pixels,
    );
    // Revisiting the first axis must reuse its binding. Moving only white
    // changes the meaning of the table without changing the sample bytes.
    let white_id = EffectType::IntegratedColor.parameter_id("wheels_hdr_white").unwrap();
    for (space, white) in [
        (WorkingColorSpace::LinearRec709, 250.),
        (WorkingColorSpace::LinearRec709, 500.),
        (WorkingColorSpace::LinearRec709, 250.),
        (WorkingColorSpace::LinearRec2020, 250.),
        (WorkingColorSpace::LinearP3D65, 250.),
        (WorkingColorSpace::AcesCg, 250.),
    ] {
        node.set_static_value_by_parameter(&white_id, PropertyValue::Float(white))
            .unwrap();
        let graph =
            compile_clip_effect_graph(std::slice::from_ref(&node), &[], TimelineTime::ZERO, space)
                .unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [Stage::Spatial { .. }, Stage::PointOps { operations, .. }, Stage::Spatial { .. }] =
            pipeline.stages()
        else {
            panic!("expected the creative and selective grades to surround one point stage")
        };
        let [Op::ColorCurves { .. }, Op::HdrGrading { grade }] = operations.as_slice() else {
            panic!("curves must precede the wheel table")
        };
        assert_eq!(
            grade.luminance_anchors().unwrap()[2..],
            [white / 100., (white + 300.) / 100.]
        );
        // The point stage separates two direct grades. Each grade retains its
        // own input and output, plus one 288-byte control block.
        let budget = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 3840, 2160).unwrap();
        assert_eq!(budget.point_stages, 1);
        assert_eq!(budget.scratch_bytes, 2 * 288);
        assert!(matches!(
            crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160),
            Err(crate::spatial_driver::GpuSpatialChainBlocker::ScratchBudgetExceeded {
                required_bytes,
                budget_bytes: 536_870_912,
            }) if required_bytes == 4 * 4096 * 2160 * 16 + 2 * 288
        ));
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: pixels.clone(),
        });
        let layer = spatial_test_layer(&frame);
        assert_eq!(layer.transform, [1., 0., 0., 0., 1., 0.]);
        let (actual, diagnostics) = readback_spatial_test_using_compositor(
            &context,
            &compositor,
            &[GpuCompositeSpatialLayer { layer, spatial_plan: Some(&pipeline) }],
            width,
            height,
            space,
        );
        let expected = EffectExecutionSession::default()
            .apply_compiled_rgba_f32(input, &graph, 0, &mut EffectProcessorControl::uncancelled())
            .unwrap();
        assert_eq!(diagnostics.spatial_point_stages, 1);
        assert_eq!(diagnostics.cpu_fallback_composites, 0);
        assert_eq!(actual.len(), pixels.len());
        assert_eq!(actual.len(), expected.pixels().len());
        assert!(actual.iter().any(|p| p[0] > 2.5));
        assert!(actual.iter().zip(&pixels).any(|(a, b)| (a[0] - b[0]).abs() > 0.1));
        for (index, (got, want)) in actual.iter().zip(expected.pixels()).enumerate() {
            for channel in 0..4 {
                let error = (got[channel] - want[channel]).abs();
                assert!(
                    error <= 1e-4,
                    "{space:?} white {white} pixel {index}, GPU {got:?}, CPU {want:?}, error {error}"
                );
            }
        }
    }
    let cache = compositor.creative_lut_diagnostics();
    assert_eq!(cache.texture_uploads, 5, "{cache:?}");
    assert!(cache.cache_hits >= 1, "{cache:?}");

    // A neutral first grade leaves the same curves and wheels followed by
    // one direct grade. This chain must still admit the full DCI raster.
    node.set_static_value_by_parameter(
        &EffectType::IntegratedColor.parameter_id("exposure").unwrap(),
        PropertyValue::Float(0.),
    )
    .unwrap();
    let graph =
        compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, WorkingColorSpace::AcesCg)
            .unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(dci.point_stages, 1);
    assert_eq!(dci.scratch_bytes, 288);
}

#[test]
fn spatial_chain_integrated_color_budgets_the_real_output_grid_and_all_temporaries() {
    let graph = compile_clip_effect_graph(
        &[authored(Grade::Selective)],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(dci.scratch_bytes, 212_336_928);
    assert_eq!(dci.scratch_texture_request(), 0);
    assert_eq!(dci.spatial_passes, 7);
    assert!(matches!(
        crate::spatial_driver::gpu_spatial_chain_plan(&pipeline,4096,2400),
        Err(crate::spatial_driver::GpuSpatialChainBlocker::ScratchBudgetExceeded {
            required_bytes, ..
        }) if required_bytes == 4096 * 2400 * 56 + 288
    ));
}
