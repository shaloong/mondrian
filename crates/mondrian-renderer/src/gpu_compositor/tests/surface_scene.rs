//! Shared production routing checks for projected sheets.
use super::*;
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
