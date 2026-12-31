//! Shared production routing checks for projected sheets.
use super::*;
use mondrian_core::ImageSampling;
use mondrian_effects::{EffectFrameExtent, EffectNode, EffectType, IDENTITY_AFFINE};
use std::sync::Arc;

pub(super) fn physical_device() -> Arc<crate::GpuContext> {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU for surface projection");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    context
}

pub(super) fn compare(expected: &[[f32; 4]], actual: &[[f32; 4]]) {
    assert_eq!(expected.len(), actual.len());
    for (index, (cpu, gpu)) in expected.iter().zip(actual).enumerate() {
        assert!(
            (0..4).all(|i| (cpu[i] - gpu[i]).abs() <= 1e-4),
            "surface pixel {index}, {cpu:?} vs {gpu:?}"
        );
    }
    eprintln!(
        "Surface max error {:e}",
        max_spatial_float_error(expected, actual)
    );
}

pub(super) fn compare_composition<const N: usize>(
    context: &crate::GpuContext,
    primary: &CpuColorFrame,
    pipeline: &CompiledEffectGpuPipeline,
    bindings: [(u32, &CpuColorFrame, [f32; 6]); N],
    expected: &[[f32; 4]],
    draws: u64,
) {
    let frame = primary.rgba_f32();
    let (width, height, working_color_space) = (frame.width, frame.height, frame.color_space);
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let mut table = GpuColorFrameResourceTable::new();
    let handles = bindings.map(|(_, frame, _)| {
        let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
            ids.allocate().unwrap(),
            frame,
            product_gpu_working_texture_format(),
            "surface-fixture",
        )
        .unwrap();
        let resource = GpuColorFrameUploader::upload(&context.device, &context.queue, &upload);
        let handle = resource.handle().clone();
        table.insert(resource).unwrap();
        handle
    });
    let gpu_bindings: [_; N] = std::array::from_fn(|index| {
        let (slot, frame, transform) = bindings[index];
        GpuSpatialAuxiliaryRaster {
            slot,
            frame: &handles[index],
            policy,
            transform,
            sampling: frame.rgba_f32().sampling,
        }
    });
    let layers = [GpuCompositeSpatialLayer {
        layer: spatial_test_layer(primary),
        spatial_plan: Some(pipeline),
    }];
    let request = || GpuCompositeSpatialRequest {
        width,
        height,
        working_color_space,
        layers: &layers,
    };
    let mut encoder = context.device.create_command_encoder(&Default::default());
    let compositor = GpuFrameCompositor::new(&context.device).unwrap();
    assert!(matches!(
        gpu_spatial_chain_plan_with_auxiliary(pipeline, width, height, &(0..N as u32-1).collect::<Vec<_>>()),
        Err(crate::GpuSpatialChainBlocker::MissingAuxiliaryInput { slot }) if slot==N as u32-1
    ));
    let record = compositor
        .record_with_auxiliary_spatial_effect_chains(
            &context.device,
            &context.queue,
            &mut encoder,
            &mut ids,
            &mut table,
            None,
            request(),
            &[&gpu_bindings],
        )
        .unwrap();
    assert_eq!(record.diagnostics.spatial_effect_passes, draws);
    assert_eq!(record.diagnostics.spatial_scratch_textures_peak, 0);
    assert_eq!(record.diagnostics.cpu_fallback_composites, 0);
    let actual =
        readback_composite_output(context, encoder, &mut table, &record.output, width, height);
    compare(expected, &actual);
}

pub(super) fn compare_graph(
    kind: EffectType,
    ports: [&str; 3],
    draws: u64,
    configure: impl FnOnce(&mut EffectNode),
) {
    use mondrian_core::{
        AssetId, PropertyValue, Rational, SampleAspectRatio, TimelineTime, VisualSourceReference,
        VisualSourceRetime, WorkingRgbaF32Frame,
    };
    use mondrian_effects::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        AuxiliaryFloatFrame, AuxiliaryFloatInput, EffectExecutionSession, EffectProcessorControl,
    };
    let context = physical_device();
    let working_color_space = WorkingColorSpace::LinearRec709;
    let source_sampling = ImageSampling::new(
        SampleAspectRatio::new(4, 3).unwrap(),
        [Rational::new(1, 2); 2],
    )
    .unwrap();
    let frame = |width, height, sampling: ImageSampling, hue: usize| {
        let data = (0..width * height)
            .map(|index| {
                let mut pixel = [0.1, -0.2, 0.35, (index % 5) as f32 * 0.25];
                pixel[hue] = 0.3 + index as f32 * 0.11;
                if kind == EffectType::Foam && hue == 2 && pixel[3] == 0. {
                    [0.; 4]
                } else {
                    pixel
                }
            })
            .collect();
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: working_color_space,
            data,
        })
    };
    let primary = frame(19, 11, source_sampling, 2);
    let a = frame(5, 3, ImageSampling::UNIT_SQUARE, 0);
    let b = frame(3, 7, source_sampling, 1);
    let transform = [0.85, 0.1, -0.05, -0.1, 0.95, 0.15];
    let policy = AuxiliaryPolicy::new(AuxiliaryResolution::Authored);
    let back = frame(7, 9, ImageSampling::UNIT_SQUARE, 1);
    let bindings = [
        (1, &a, IDENTITY_AFFINE),
        (2, &b, transform),
        (0, &back, [1., 0., 0.05, 0., 0.8, 0.12]),
    ];
    let inputs = bindings.map(|(slot, frame, transform)| AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(frame),
            policy,
            transform,
        },
    });
    let mut node = instantiate_effect_node(kind.clone()).unwrap();
    let mut set = |key: &str, value| {
        node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap()
    };
    for (index, role) in ports.into_iter().enumerate() {
        set(
            role,
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(index as i64 - 1, 12).unwrap(),
                    ..Default::default()
                },
            }),
        );
    }
    configure(&mut node);
    let graph =
        compile_clip_effect_graph(&[node], &[], TimelineTime::ONE, working_color_space).unwrap();
    assert_eq!(graph.auxiliary_inputs().len(), 3);
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
        .unwrap()
        .with_image_sampling(source_sampling);
    let reference = EffectExecutionSession::default()
        .apply_compiled_rgba_f32_with_auxiliary(
            crate::timeline_auxiliary_frame_view(&primary),
            &graph,
            0,
            &inputs,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(reference.extent(), EffectFrameExtent::new(19, 11));
    assert_eq!(reference.sampling(), source_sampling);
    assert!(reference
        .pixels()
        .iter()
        .zip(crate::timeline_auxiliary_frame_view(&primary).pixels())
        .any(|(a, b)| (a[1] - b[1]).abs() > 0.1));
    compare_composition(
        &context,
        &primary,
        &pipeline,
        bindings,
        reference.pixels(),
        draws,
    );
}
