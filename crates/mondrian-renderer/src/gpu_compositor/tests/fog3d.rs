use super::*;
use crate::{
    fog3d_gpu::Fog3DGpu,
    multi_source_gpu::{MultiSourceJob, SourceRaster},
};
use mondrian_core::{
    AssetId, ImageSampling, PropertyValue, TimelineTime, VisualSourceReference, VisualSourceRetime,
    WorkingRgbaF32Frame,
};
use mondrian_effects::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryFloatFrame, AuxiliaryFloatInput, EffectExecutionSession, EffectFrameExtent,
    EffectGpuStage, EffectProcessorControl, EffectType, IDENTITY_AFFINE,
};

fn compare(expected: &[[f32; 4]], actual: &[[f32; 4]]) {
    assert_eq!(expected.len(), actual.len());
    for (i, (a, b)) in expected.iter().zip(actual).enumerate() {
        assert!(
            (0..4).all(|c| (a[c] - b[c]).abs() <= 1e-4),
            "fog {i} {a:?} vs {b:?}"
        );
    }
}

#[test]
fn spatial_chain_fog_3d_distinguishes_native_infinity_and_affine_gradient_without_fallback() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU for fog");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let (device, queue) = (&context.device, &context.queue);
    let compositor = GpuFrameCompositor::new(device).unwrap();
    let kernel = Fog3DGpu::new(device);
    let working_color_space = WorkingColorSpace::LinearRec709;
    let sampling = ImageSampling::UNIT_SQUARE;
    let (width, height) = (47, 31);
    let frame = |width, height, f: fn(u32) -> [f32; 4]| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            data: (0..width * height).map(f).collect(),
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: working_color_space,
        })
    };
    let primary = frame(width, height, |i| [0.3, -0.125, 1.8, (i % 5) as f32 * 0.25]);
    let z = frame(73, 27, |i| match i % 11 {
        0 => [0., 1., 0., 1.],
        1 => [0.; 4],
        2 => [0., 0., 0., 1.],
        3 => [f32::MAX, 0., 0., 1.],
        4 => [f32::from_bits(1), 0., 0., 1.],
        _ => [(i % 19) as f32 * 0.5, 0., 0., 1.],
    });
    let tint = frame(29, 17, |i| {
        if i.is_multiple_of(3) {
            [99., 11., 3., 0.]
        } else {
            [(i % 7) as f32, 0.125, -0.5, (i % 4) as f32 / 3.]
        }
    });
    let transform = [0.9, 0.1, -0.14, -0.05, 0.95, 0.11];
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let bindings = [(0, &z, IDENTITY_AFFINE), (1, &tint, transform)];
    let inputs = bindings.map(|(slot, frame, m)| AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(frame),
            transform: m,
            policy,
        },
    });
    let source = key_cleaner_upload(&context, &primary.rgba_f32().data, width, height);
    let raw_data = key_cleaner_upload(&context, &z.rgba_f32().data, 73, 27);
    let raw_color = key_cleaner_upload(&context, &tint.rgba_f32().data, 29, 17);
    let output = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("fog.raw"),
        size: source.size(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let handles = bindings.map(|(_, frame, _)| {
        let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
            ids.allocate().unwrap(),
            frame,
            product_gpu_working_texture_format(),
            "fog.input",
        )
        .unwrap();
        let resource = GpuColorFrameUploader::upload(device, queue, &upload);
        let handle = resource.handle().clone();
        table.insert(resource).unwrap();
        handle
    });
    let gpu: [_; 2] = std::array::from_fn(|i| GpuSpatialAuxiliaryRaster {
        slot: bindings[i].0,
        frame: &handles[i],
        policy,
        transform: bindings[i].2,
        sampling,
    });
    for (bound, start, end, background) in [
        (false, 0., 0., 1.),
        (true, 1., 8., 0.5),
        (true, 7., -1., 0.),
        (true, -f32::MAX, f32::MAX, 1.),
    ] {
        let kind = EffectType::Fog3D;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let mut set = |name: &str, value| {
            node.set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                .unwrap()
        };
        for (name, value) in [
            ("start_depth", start),
            ("end_depth", end),
            ("opacity", 85.),
            ("scattering", 24.),
            ("fog_background", background),
            ("layer_contribution", 97.),
        ] {
            set(name, PropertyValue::Float(value));
        }
        if bound {
            set(
                "gradient_layer",
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: VisualSourceRetime {
                        time_offset: TimelineTime::new(-1, 24).unwrap(),
                        ..Default::default()
                    },
                }),
            );
        }
        let count = 1 + usize::from(bound);
        let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ONE, working_color_space)
            .unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial { pass, .. }] = pipeline.stages() else {
            panic!("one spatial fog stage");
        };
        assert_eq!(
            pass.multi_source_slots().unwrap(),
            [Some(0), bound.then_some(1)]
        );
        let budget =
            crate::multi_source_gpu::plan(pass, EffectFrameExtent::new(4096, 2160)).unwrap();
        assert_eq!(
            (budget.draws, budget.scratch_bytes, budget.private_textures),
            (1, 64, 0)
        );
        assert!(
            gpu_spatial_chain_plan_with_auxiliary(&pipeline, width, height, &[0][..count - 1])
                .is_err()
        );
        let expected = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                crate::timeline_auxiliary_frame_view(&primary),
                &graph,
                0,
                &inputs[..count],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert!(max_spatial_float_error(expected.pixels(), &primary.rgba_f32().data) > 0.1);
        let sources = [
            Some(SourceRaster {
                texture: &raw_data,
                sampling,
                transform: IDENTITY_AFFINE,
            }),
            bound.then_some(SourceRaster { texture: &raw_color, sampling, transform }),
        ];
        let mut encoder = device.create_command_encoder(&Default::default());
        kernel
            .record(MultiSourceJob {
                device,
                encoder: &mut encoder,
                pass,
                primary: &source,
                output: &output,
                sources: &sources,
            })
            .unwrap();
        queue.submit(Some(encoder.finish()));
        compare(
            expected.pixels(),
            &key_cleaner_readback(&context, &output, width, height),
        );
        let layers = [GpuCompositeSpatialLayer {
            layer: spatial_test_layer(&primary),
            spatial_plan: Some(&pipeline),
        }];
        let mut encoder = device.create_command_encoder(&Default::default());
        let record = compositor
            .record_with_auxiliary_spatial_effect_chains(
                device,
                queue,
                &mut encoder,
                &mut ids,
                &mut table,
                None,
                GpuCompositeSpatialRequest {
                    width,
                    height,
                    working_color_space,
                    layers: &layers,
                },
                &[&gpu[..count]],
            )
            .unwrap();
        assert_eq!(record.diagnostics.spatial_effect_passes, 1);
        assert_eq!(record.diagnostics.spatial_scratch_textures_peak, 0);
        assert_eq!(record.diagnostics.cpu_fallback_composites, 0);
        let actual =
            readback_composite_output(&context, encoder, &mut table, &record.output, width, height);
        let visible = expected
            .pixels()
            .iter()
            .map(|&p| if p[3] == 0. { [0.; 4] } else { p })
            .collect::<Vec<_>>();
        compare(&visible, &actual);
    }
}
