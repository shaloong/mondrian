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
            &context,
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
        &context,
        EffectFrameExtent::new(127, 73),
        &graph,
        4,
        true,
        |plan| {
            assert_eq!(plan.spatial_passes, 4);
            assert_eq!(plan.point_stages, 0);
        },
    );
    compare_expanded(&context, false);
    compare_expanded(&context, true);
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
