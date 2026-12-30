use super::*;
use mondrian_effects::{RadialBlurGrade, RadialBlurMode};

#[test]
fn gpu_radial_blur_preserves_jitter_and_coverage_at_large_coordinates() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for radial blur");
    let executor = EffectSpatialGpu::new(&context.device);
    let mut worst = 0f32;
    for (width, height, amount, centre, best, seed) in [
        (8192, 3, 11.5, [4095.5, 1.], false, 91),
        (1, 8192, 250., [-281.75, 431.], true, 10000),
        (8192, 1, 999.75, [18.25, -235.75], true, 62),
        (17, 7, 0.0001, [100000000., -12345678.], false, 0),
        (15, 33, 0.005, [86.25, -7.], true, 910),
        (37, 4, 1., [3., 1.], false, 0),
        (7, 9, 0., [2., 3.], true, 1),
        (1, 1, 10., [0., 0.], false, 65),
        (253, 141, 97., [157.5, 81.], true, 128),
        (79, 123, 24., [2000., -2312.], false, 170),
        (29, 9, 10., [f32::MAX, -f32::MAX], false, 1),
        (53, 29, 8., [8., 7.], false, u32::MAX),
        (641, 353, 1000., [320., 176.], true, 777),
    ] {
        for mode in [RadialBlurMode::Spin, RadialBlurMode::Zoom] {
            let grade = RadialBlurGrade::new(amount, centre, mode, best, seed).unwrap();
            let pass = EffectGpuSpatialPass::RadialBlur { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
            let mut expected: Vec<_> = (0..width * height)
                .map(|i| {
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
            assert!(mondrian_effects::radial_blur_frame_f32(
                &mut expected,
                width as usize,
                height as usize,
                grade
            ));
            assert_eq!(actual.len(), expected.len());
            let mut max = 0f32;
            for (cpu, gpu) in expected.iter().zip(&actual) {
                for c in 0..4 {
                    let error = (cpu[c] - gpu[c]).abs();
                    max = max.max(if error.is_finite() {
                        error
                    } else {
                        f32::INFINITY
                    });
                }
            }
            eprintln!("radial raw {width}x{height} {grade:?} with readback {elapsed:?}: {max:e}");
            worst = worst.max(max);
        }
    }
    assert!(worst <= 1e-4, "maximum channel error {worst}");
}
