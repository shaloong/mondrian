use super::*;
use crate::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectFrameExtent,
    EffectGpuSpatialPass, EffectGpuStage, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace};

#[test]
fn vr_converter_authors_and_executes_a_centered_packed_grid() {
    let mut node = instantiate_effect_node(EffectType::VrConverter).unwrap();
    assert_eq!(node.properties.iter().count(), 9);
    let compile = |node: &EffectNode| {
        compile_clip_effect_graph(
            std::slice::from_ref(node),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap()
    };
    let initial = compile(&node);
    let extent = EffectFrameExtent::new(18, 6);
    assert_eq!(
        initial.output_raster_bounds(extent).unwrap().extent(),
        EffectFrameExtent::new(256, 171)
    );
    for (key, value) in [
        ("input_projection", PropertyValue::Enum("cube_3x2".into())),
        (
            "output_projection",
            PropertyValue::Enum("equidistant_fisheye".into()),
        ),
        ("layout", PropertyValue::Enum("side_by_side".into())),
        ("output_width", PropertyValue::Int(258)),
        ("pan_y", PropertyValue::Float(90.)),
        ("invert", PropertyValue::Bool(true)),
    ] {
        node.set_static_value_by_parameter(&node.effect_type.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    let graph = compile(&node);
    assert!(graph.uses_source_grid_observation());
    assert_eq!(
        graph.image_scale_requirement(),
        crate::EffectImageScaleRequirement::Unit
    );
    let bounds = graph.output_raster_bounds(extent).unwrap();
    assert_eq!(bounds.extent(), EffectFrameExtent::new(258, 129));
    assert_eq!(bounds.origin_half_pixels(), [-240, -123]);
    assert_eq!(
        crate::estimate_compiled_float_raster_working_bytes(&graph, extent, &[]).unwrap(),
        (18 * 6 + 258 * 129) * 16
    );
    let malformed = EffectFrameExtent::new(5, 6);
    assert!(graph.output_raster_bounds(malformed).is_err());
    assert!(crate::estimate_compiled_float_raster_working_bytes(&graph, malformed, &[]).is_err());
    let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::VrConverter { grade }, ..
    }] = plan.stages()
    else {
        panic!("expected exactly one projection pass")
    };
    assert_eq!(grade.output_extent(), bounds.extent());
    let input = (0..108).map(|i| [(i % 18 / 3) as f32, i as f32, 2., 0.5]).collect::<Vec<_>>();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let output = apply_compiled_effect_graph_rgba_f32(
        EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &input),
        &graph,
        0,
    )
    .unwrap();
    assert_eq!(output.extent(), bounds.extent());
    assert_eq!(output.pixels()[0], [0.; 4]);
    assert_eq!(output.pixels()[64 * 258 + 64], [1., 22., 2., 0.5]);
    assert_eq!(output.pixels()[64 * 258 + 193], [4., 31., 2., 0.5]);
}
