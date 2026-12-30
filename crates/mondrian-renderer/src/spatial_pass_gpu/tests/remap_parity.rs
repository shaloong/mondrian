use super::*;

/// Compare raw straight pixels before compositing can erase hidden RGB.
pub(super) struct RemapParity {
    context: std::sync::Arc<crate::GpuContext>,
    executor: EffectSpatialGpu,
}
impl RemapParity {
    pub(super) fn new() -> Self {
        let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
            .expect("GPU required for raw remap parity");
        assert!(matches!(
            context.adapter.get_info().device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ));
        let executor = EffectSpatialGpu::new(&context.device);
        Self { context, executor }
    }

    pub(super) fn compare(
        &self,
        pass: &EffectGpuSpatialPass,
        width: u32,
        height: u32,
        cpu: impl FnOnce(&mut [[f32; 4]], usize, usize) -> bool,
    ) {
        let Self { context, executor } = self;
        assert_eq!(EffectSpatialGpu::texture_pass_count(pass).unwrap(), 0);
        let mut pixels: Vec<_> = (0..width * height)
            .map(|i| {
                let x = (i * 43 % 127) as f32 / 126.;
                [
                    3. * x - 1.,
                    1. - x,
                    0.5 - x,
                    [0., 0., 1e-22, 0., 1. / 65535., 0.5, 1.][(i % 7) as usize],
                ]
            })
            .collect();
        let source = upload(context, &pixels, width, height);
        let buffers = scratch(context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let result = executor
            .record(
                &context.device,
                &mut encoder,
                pass,
                &source,
                &buffers,
                width,
                height,
            )
            .unwrap();
        assert_eq!(result, buffers[0]);
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(context, &result, width, height);
        assert!(cpu(&mut pixels, width as usize, height as usize));
        assert_eq!(gpu.len(), pixels.len());
        let mut peak = 0f32;
        for (i, (a, b)) in pixels.iter().zip(&gpu).enumerate() {
            for c in 0..4 {
                let error = (a[c] - b[c]).abs();
                assert!(
                    error <= 1e-4,
                    "{width}x{height} {pass:?}, pixel {i}, CPU {a:?}, GPU {b:?}"
                );
                peak = peak.max(error);
            }
        }
        eprintln!("raw {width}x{height} {pass:?}: {peak:e}");
    }
}
