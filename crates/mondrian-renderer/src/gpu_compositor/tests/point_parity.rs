//! Read a fused point stage before blending can discard hidden RGB.
use super::*;

pub(super) fn readback(
    context: &PointParityContext,
    frame: &CpuColorFrame,
    plan: &CompiledEffectGpuPlan,
) -> Vec<[f32; 4]> {
    let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
    let upload = GpuColorFrameUploadPlan::from_cpu_color_frame(
        ids.allocate().unwrap(),
        frame,
        product_gpu_working_texture_format(),
        "test-point-stage-input",
    )
    .unwrap();
    let resource = GpuColorFrameUploader::upload(&context.device, &context.queue, &upload);
    let input = resource.handle().clone();
    let mut table = GpuColorFrameResourceTable::new();
    table.insert(resource).unwrap();
    let mut encoder = context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("test-point-stage"),
    });
    let record = context
        .compositor
        .record_point_effect_pass(
            &context.device,
            &context.queue,
            &mut encoder,
            &mut ids,
            &mut table,
            None,
            &input,
            plan,
            0,
        )
        .expect("standalone GPU point stage");
    let descriptor = input.descriptor();
    assert_eq!(record.output.descriptor(), descriptor);
    assert_eq!(
        record.processed_pixels,
        u64::from(descriptor.width) * u64::from(descriptor.height)
    );
    let pixels = readback_composite_output(
        context,
        encoder,
        &mut table,
        &record.output,
        descriptor.width,
        descriptor.height,
    );
    context.compositor.clear_frame_resources();
    pixels
}
