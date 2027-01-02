use super::*;

#[test]
fn spatial_chain_surface_map_projects_an_authored_non_square_raster() {
    use mondrian_core::{ImageSampling, PropertyValue, Rational, SampleAspectRatio, TimelineTime};
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
        lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectType, EffectValueFormat,
        EffectWorkingPrecision,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("real GPU adapter for Surface Map parity");
    let extent = EffectFrameExtent::new(23, 17);
    let [width, height] = [extent.width(), extent.height()];
    let space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(3, 4), Rational::new(1, 2)],
    )
    .unwrap();
    let mut pixels = spatial_test_pixels(width, height);
    pixels[10 * width as usize + 9] = [4.5, 2.0, 0.25, 1.0];
    let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
        width,
        height,
        sampling,
        color_space: space,
        alpha: ColorFrameAlpha::StraightCoverage,
        data: pixels.clone(),
    });
    let kind = EffectType::SurfaceMap;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        ("offset", PropertyValue::Vec2([15.25, 17.25].into())),
        ("radius", PropertyValue::Float(15.8)),
        ("rotation_y", PropertyValue::Float(31.0)),
        ("rotation_z", PropertyValue::Float(-17.0)),
        ("reflective", PropertyValue::Float(28.)),
        ("transparency_falloff", PropertyValue::Bool(true)),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    let graph = compile_clip_effect_graph(&[effect], &[], TimelineTime::ZERO, space).unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(sampling);
    let dci = crate::spatial_driver::gpu_spatial_chain_plan(&pipeline, 4096, 2160).unwrap();
    assert_eq!(dci.spatial_passes, 1);
    assert_eq!(dci.scratch_texture_request(), 0);
    assert_eq!(
        dci.scratch_bytes,
        crate::mapped_surface_gpu::SURFACE_MAP_CONTROL_BYTES
    );
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let reference = apply_compiled_effect_graph_rgba_f32(
        EffectFloatFrameView::new(extent, format, sampling, &pixels),
        &graph,
        0,
    )
    .unwrap();
    assert!(reference.pixels().iter().any(|px| px[3] > 0.2));
    assert_eq!(reference.pixels()[0], [0.; 4]);
    assert!(max_spatial_float_error(reference.pixels(), &pixels) > 0.25);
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
    let error = max_spatial_float_error(reference.pixels(), &actual);
    eprintln!("Surface Map non-square, Float32 absolute error {error:.9e}");
    assert_spatial_chain_matches(reference.pixels(), &actual);
}

#[test]
fn spatial_chain_surface_map_uses_separate_reflections() {
    use mondrian_effects::{
        surface_map::{SurfaceMapGrade, SurfaceParameters, SurfaceShape, SurfaceSide},
        AuxiliaryRole, AuxiliarySampling, EffectRenderOp,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("real GPU adapter for Surface Map reflection parity");
    let cases = [
        (SurfaceShape::Sphere, SurfaceSide::Both),
        (SurfaceShape::Cylinder, SurfaceSide::Outside),
        (SurfaceShape::Cylinder, SurfaceSide::Both),
        (SurfaceShape::Sphere, SurfaceSide::Inside),
    ]
    .into_iter()
    .map(|(shape, side)| {
        let grade = SurfaceMapGrade::new(SurfaceParameters {
            shape,
            side,
            offset: [3.45, 2.65],
            radius: 2.33,
            rotation: [23., -31., 8.],
            reflective: 63.,
            internal_shadows: true,
            transparency_falloff: true,
            ..Default::default()
        })
        .unwrap();
        (
            EffectRenderOp::SurfaceMap { grade: std::sync::Arc::new(grade) },
            AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            [0.83, 0.12, 0.08, -0.07, 0.89, 0.05],
        )
    });
    assert_auxiliary_texture_cases(&context, AuxiliaryRole::Map, cases);
}
