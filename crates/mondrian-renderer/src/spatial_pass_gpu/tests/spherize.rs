use super::*;

#[test]
fn gpu_spherize_preserves_hidden_colours_and_resolves_the_full_radius_at_eight_k() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for spherize");
    let executor = EffectSpatialGpu::new(&context.device);
    for (width, height, radius, centre) in [
        (1, 1, 2500., [0., 0.]),
        (19, 9, 0., [6., 2.]),
        (31, 9, 0.75, [6.05, 2.125]),
        (13, 13, 5., [6., 6.]),
        (31, 17, 2500., [f32::MAX, -f32::MAX]),
        (5, 8192, 2500., [2.125, 5000.125]),
        (8192, 5, 2500., [4095.75, 2.5]),
        (8192, 1, 2499.9998, [2500., 0.]),
        (401, 169, 203.875, [199.5, 77.375]),
        (113, 71, 149.125, [-91.25, -21.625]),
        (503, 421, 2500., [2510.5, 210.125]),
    ] {
        let grade = mondrian_effects::SpherizeGrade::new(radius, centre).unwrap();
        let pass = EffectGpuSpatialPass::Spherize { grade };
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass).unwrap(), 0);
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
        let source = upload(&context, &pixels, width, height);
        let buffers = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let result = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &buffers,
                width,
                height,
            )
            .unwrap();
        assert_eq!(result, buffers[0]);
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &result, width, height);
        assert!(mondrian_effects::spherize_frame_f32(
            &mut pixels,
            width as usize,
            height as usize,
            grade
        ));
        assert_eq!(gpu.len(), pixels.len());
        let mut peak = 0f32;
        for (i, (a, b)) in pixels.iter().zip(&gpu).enumerate() {
            for c in 0..4 {
                let error = (a[c] - b[c]).abs();
                assert!(
                    error <= 1e-4,
                    "{width}x{height} {grade:?}, pixel {i}, CPU {a:?}, GPU {b:?}"
                );
                peak = peak.max(error);
            }
        }
        eprintln!("spherize raw {width}x{height} {grade:?}: {peak:e}");
    }
}
