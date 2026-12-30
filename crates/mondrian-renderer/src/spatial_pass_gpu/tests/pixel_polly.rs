use super::*;
use mondrian_effects::{pixel_polly_frame_f32, PixelPollyGrade};

#[test]
fn pixel_polly_raw_device_samples_preserve_coverage_and_reject_invalid_taps() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = EffectSpatialGpu::new(&context.device);
    for (shape, w, h, spacing, time) in [
        (1, 23, 17, 3., -1.),
        (2, 37, 29, 1., 0.),
        (3, 8192, 3, 3.125, 0.004),
        (4, 61, 41, 5., 0.),
        (5, 39, 27, 9.5, 0.05),
        (2, 73, 53, 1., 0.25),
        (3, 61, 41, 3.33333, 0.05),
        (2, 1, 153, 1.5, 0.001),
        (4, 3, 4096, 7.5, 0.01),
        (5, 13, 7, 250., 0.),
    ] {
        let grade = PixelPollyGrade::new(
            -56.,
            0.05,
            211.,
            [17., 13.],
            0.12,
            0.23,
            spacing,
            shape,
            0.,
            time,
            23.976,
        )
        .unwrap();
        let input: Vec<_> = (0..w * h)
            .map(|i| {
                [
                    if time >= 0. && i % 23 == 1 {
                        f32::NAN
                    } else {
                        -3.
                    },
                    (i % 200) as f32 / 10.,
                    1.3,
                    [1., 0., 1e-7, 0.25][i as usize % 4],
                ]
            })
            .collect();
        let src = upload(&context, &input, w, h);
        let dst = scratch(&context, w, h, 1);
        let pass = EffectGpuSpatialPass::PixelPolly { grade };
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let result =
            executor.record(&context.device, &mut encoder, &pass, &src, &dst, w, h).unwrap();
        assert_eq!(result, dst[0]);
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &result, w, h);
        let mut expected = vec![[0.; 4]; input.len()];
        pixel_polly_frame_f32(&input, &mut expected, w as usize, h as usize, &grade).unwrap();
        assert_eq!(expected.len(), actual.len());
        for (i, (cpu, gpu)) in expected.iter().zip(actual).enumerate() {
            if time < 0. || cpu[3] == 0. {
                assert_eq!(cpu.map(f32::to_bits), gpu.map(f32::to_bits));
            } else {
                assert!(gpu[3] > 0.);
                assert!(
                    (0..4).all(|c| (cpu[c] - gpu[c]).abs() <= 1e-4),
                    "{w}x{h} shape {shape} pixel {i}: {cpu:?} vs {gpu:?}"
                );
            }
        }
    }
}
