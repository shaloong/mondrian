use super::*;
use crate::camera_lens_blur_gpu::LensBlurInputs;
use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio};
use mondrian_effects::{
    compile_reference_render_graph, depth_blur_frame_f32, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution, AuxiliaryRole, DepthBlurGrade,
    DepthBlurParameters, EffectColorDomain, EffectColorDomainContract, EffectFloatFrameView,
    EffectFrameExtent, EffectGpuStage, EffectGraphBuilderState, EffectRenderOp, EffectValueFormat,
    EffectWorkingPrecision, LensMapChannel,
};

#[test]
fn depth_blur_non_square_grid_preserves_tiny_coverage_before_compositing() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
    ));
    let executor = EffectSpatialGpu::new(&context.device);
    let (w, h) = (37, 19);
    let extent = EffectFrameExtent::new(w, h);
    let sampling = ImageSampling::new(
        SampleAspectRatio::new(2, 1).unwrap(),
        [Rational::new(3, 4), Rational::new(1, 2)],
    )
    .unwrap();
    let pixels: Vec<_> = (0..w * h)
        .map(|i| {
            if i % 5 == 0 {
                [8., -9., 1., 0.]
            } else {
                [(i % 17) as f32 / 5., -0.25, 0.7, 1e-5]
            }
        })
        .collect();
    let depth = [[0.25, 0., 0., 0.], [0.75, 0., 0., 1.], [1., 0., 0., 0.]];
    let source = upload(&context, &pixels, w, h);
    let map_texture = upload(&context, &depth, 3, 1);
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let primary = EffectFloatFrameView::new(extent, format, sampling, &pixels);
    let map = AuxiliaryFloatFrame::new(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(3, 1),
            format,
            ImageSampling::UNIT_SQUARE,
            &depth,
        ),
        AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
    );
    for [radius_x, radius_y] in [[18., 0.], [0., 12.], [75., 50.]] {
        let grade = DepthBlurGrade::new(DepthBlurParameters {
            radius_x,
            radius_y,
            lock_xy: false,
            focal_point: 0.25,
            map_channel: LensMapChannel::Red,
            ..Default::default()
        })
        .unwrap();
        let expected = depth_blur_frame_f32(primary, map, &grade).unwrap();
        assert!(expected.pixels().iter().zip(&pixels).any(|(a, b)| (a[0] - b[0]).abs() > 0.1));
        let mut graph = EffectGraphBuilderState::new();
        let aux = graph.append_external_input(7, format, EffectColorDomainContract::SCENE_LINEAR);
        let policy = grade.auxiliary_sampling();
        let output = graph.add_auxiliary_effect(
            graph.source(),
            aux,
            EffectRenderOp::DepthBlur { grade },
            AuxiliaryRole::Map,
            policy,
        );
        graph.set_current_output(output);
        let compiled = compile_reference_render_graph(graph.finish()).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&compiled)
            .unwrap()
            .with_image_sampling(sampling);
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("expected exactly one bound aperture pass")
        };
        let destination = scratch(&context, w, h, 1);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        executor
            .record_camera_lens_blur(
                &context.device,
                &mut encoder,
                pass,
                LensBlurInputs {
                    source: &source,
                    destination: &destination[0],
                    raster_stage: extent.into(),
                    auxiliary: Some((
                        &map_texture,
                        ImageSampling::UNIT_SQUARE,
                        [1., 0., 0., 0., 1., 0.],
                    )),
                },
            )
            .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &destination[0], w, h);
        assert_eq!(actual.len(), expected.pixels().len());
        for (index, (cpu, gpu)) in expected.pixels().iter().zip(actual).enumerate() {
            assert!(
                (cpu[3] - gpu[3]).abs() <= 1e-9,
                "pixel {index}: {cpu:?} vs {gpu:?}"
            );
            assert!(
                (0..3).all(|c| (cpu[c] - gpu[c]).abs() <= 1e-4),
                "pixel {index}, radii ({radius_x},{radius_y}): {cpu:?} vs {gpu:?}"
            );
        }
    }
}
