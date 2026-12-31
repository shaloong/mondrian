use super::*;
use mondrian_core::{ImageSampling, TimelineTime};
use mondrian_effects::{
    apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, EffectFloatFrameView, EffectFrameExtent, EffectGpuStage,
    EffectValueFormat, EffectWorkingPrecision, VrFrameLayout, VrProjection,
};

#[test]
fn vr_converter_graph_projects_all_pairs_and_composites_on_the_exact_layer_center() {
    use mondrian_core::automation::PropertyValue;
    use mondrian_effects::EffectType;

    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("hardware required for VR conversion");
    assert_ne!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::Cpu
    );
    let space = WorkingColorSpace::LinearRec709;
    let extent = EffectFrameExtent::new(55, 31);
    let pixels = (0..extent.width() * extent.height())
        .map(|i| {
            let k = i.wrapping_mul(0xdef01535);
            let c = |n: u32| ((k >> n & 255) as f32 - 110.) / 32.;
            [
                c(0),
                c(8),
                c(16),
                [0., 1e-5, 0.4, 1., 1., 0.75][(i % 6) as usize],
            ]
        })
        .collect::<Vec<_>>();
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let mut executor = None;
    let source = key_cleaner_upload(&context, &pixels, extent.width(), extent.height());
    for (i, input) in VrProjection::ALL.into_iter().enumerate() {
        for (j, output) in VrProjection::ALL.into_iter().enumerate() {
            let composite = i == 0 && j == 0;
            let layout = VrFrameLayout::ALL[(i + j) % 3];
            let mut node = instantiate_effect_node(EffectType::VrConverter).unwrap();
            for (key, value) in [
                ("input_projection", PropertyValue::Enum(input.key().into())),
                (
                    "output_projection",
                    PropertyValue::Enum(output.key().into()),
                ),
                ("layout", PropertyValue::Enum(layout.key().into())),
                (
                    "output_width",
                    PropertyValue::Int(if composite { 256 } else { 257 }),
                ),
                (
                    "fov",
                    PropertyValue::Float(if i == 1 { 360. } else { 180. }),
                ),
                ("tilt_x", PropertyValue::Float(13.)),
                ("pan_y", PropertyValue::Float(57.)),
                ("roll_z", PropertyValue::Float(-171.)),
                ("invert", PropertyValue::Bool(i == 2)),
            ] {
                node.set_static_value_by_parameter(
                    &node.effect_type.parameter_id(key).unwrap(),
                    value,
                )
                .unwrap();
            }
            let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ZERO, space).unwrap();
            let bounds = graph.output_raster_bounds(extent).unwrap();
            let (width, height) = (bounds.extent().width(), bounds.extent().height());
            let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
                panic!("one spatial stage required")
            };
            assert_eq!(pass.name(), "vr_converter");
            let expected = apply_compiled_effect_graph_rgba_f32(
                EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &pixels),
                &graph,
                0,
            )
            .unwrap();
            assert_eq!(expected.extent(), bounds.extent());
            assert!(expected.pixels().iter().any(|p| p[3] > 0.4));
            if composite {
                let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
                    width: extent.width(),
                    height: extent.height(),
                    sampling: ImageSampling::UNIT_SQUARE,
                    alpha: ColorFrameAlpha::StraightCoverage,
                    color_space: space,
                    data: pixels.clone(),
                });
                let mut layer = spatial_test_layer(&frame);
                let [x, y] = bounds.origin_half_pixels();
                layer.transform[2] = -0.5 * x as f32;
                layer.transform[5] = -0.5 * y as f32;
                let (actual, d) = readback_spatial_test_composite_with_diagnostics(
                    &context,
                    &[GpuCompositeSpatialLayer { layer, spatial_plan: Some(&pipeline) }],
                    width,
                    height,
                    space,
                );
                assert_eq!(d.spatial_effect_passes, 1);
                assert_eq!(d.spatial_scratch_textures_peak, 0);
                assert_eq!(d.cpu_fallback_composites, 0);
                assert_eq!(actual.len(), expected.pixels().len());
                assert!(actual.iter().flatten().all(|v| v.is_finite()));
                let error = max_spatial_float_error(expected.pixels(), &actual);
                assert!(error <= 1e-4, "VR composite error {error:e}");
            }
            let recorder = executor.get_or_insert_with(|| {
                crate::spatial_pass_gpu::EffectSpatialGpu::new(&context.device)
            });
            let destination = key_cleaner_scratch(&context, width, height, 1);
            let mut encoder = context.device.create_command_encoder(&Default::default());
            let result = recorder
                .record(
                    &context.device,
                    &mut encoder,
                    pass,
                    &source,
                    &destination,
                    width,
                    height,
                )
                .unwrap();
            context.queue.submit(Some(encoder.finish()));
            let actual = key_cleaner_readback(&context, &result, width, height);
            assert!(actual.iter().flatten().all(|v| v.is_finite()));
            assert_eq!(expected.pixels().len(), actual.len());
            let error = max_spatial_float_error(expected.pixels(), &actual);
            assert!(
                error <= 1e-4,
                "{input:?} to {output:?} {layout:?} error {error:e}"
            );
        }
    }
}
