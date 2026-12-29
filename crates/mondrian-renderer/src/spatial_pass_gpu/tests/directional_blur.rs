use super::*;

#[test]
fn gpu_directional_blur_matches_integrated_line_exposures() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for directional blur");
    let executor = EffectSpatialGpu::new(&context.device);
    for (width, height, length, direction_degrees) in [
        (17, 19, 0., 30.),
        (9, 7, 0.0001, 0.),
        (1, 1, 0.75, -13.),
        (5, 1, 0.5, 0.),
        (1, 5, 1., 90.),
        (3, 17, 1.75, 30.),
        (23, 9, 2., -90.),
        (9, 5, 3., 45.),
        (13, 19, 4.75, 180.),
        (7, 33, 7.25, 270.),
        (5, 7, 11.5, 0.),
        (123, 87, 12.5, 135.),
        (67, 99, 61., -89.999),
        (123, 97, 81., 0.0001),
        (259, 29, 128.75, 0.),
        (17, 271, 130.5, 90.),
        (71, 9, 145.75, 0.),
        (7, 31, 300.25, 90.),
        (1024, 1, 512., 180.),
        (1, 8192, 1000., -90.),
        (8192, 1, 999.5, 0.),
        (8192, 3, 3.125, 24.25),
        (1, 8192, 999.75, 64.),
        (391, 23, 87., f32::MAX),
        (253, 47, 513.125, -45.),
        (259, 39, 1000., -73.),
        (641, 353, 1000., 28.5),
    ] {
        let pass = EffectGpuSpatialPass::DirectionalBlur { length, direction_degrees };
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
        let mut expected: Vec<_> = (0..width * height)
            .map(|i| {
                if length == 512. {
                    return [f32::from(i % 4 == 0), 0., 0., 1.];
                }
                let v = (i * 71 % 173) as f32 / 172.;
                [
                    v * 3. - 1.,
                    0.4 - v,
                    1.7 - v,
                    [0., 1., 0.125, 1. / 65535., 1e-21, 0., 1.][i as usize % 7],
                ]
            })
            .collect();
        let source = upload(&context, &expected, width, height);
        let target = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let result = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &target,
                width,
                height,
            )
            .unwrap();
        assert_eq!(result, target[0]);
        let start = std::time::Instant::now();
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &result, width, height);
        let elapsed = start.elapsed();
        assert!(mondrian_effects::directional_blur_frame_f32(
            &mut expected,
            width as usize,
            height as usize,
            length,
            direction_degrees
        ));
        assert_eq!(expected.len(), actual.len());
        let mut max = 0f32;
        for (i, (cpu, gpu)) in expected.iter().zip(&actual).enumerate() {
            for c in 0..4 {
                let error = (cpu[c] - gpu[c]).abs();
                assert!(
                    error <= 1e-4,
                    "{pass:?} {width}×{height} at {i}: {cpu:?} vs {gpu:?}"
                );
                max = max.max(error);
            }
        }
        if length == 512. {
            for p in &actual[256..768] {
                assert!((p[0] - 0.25).abs() <= 1e-6);
            }
        }
        eprintln!("directional raw {width}x{height} {pass:?} with readback {elapsed:?}: {max:e}");
    }
}
