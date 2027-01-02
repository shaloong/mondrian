use super::*;
use mondrian_effects::{sharpen_frame_f32, SharpenGrade};

#[test]
fn gpu_sharpen_matches_the_full_gain_range_and_mirrored_edges() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for sharpening");
    let executor = EffectSpatialGpu::new(&context.device);
    for (width, height, gain) in [
        (9, 7, 0.),
        (1, 1, 40.),
        (2, 1, 20.),
        (1, 2, 40.),
        (2, 3, 2.),
        (9, 5, 0.00001),
        (15, 17, 0.25),
        (16, 16, 0.5),
        (17, 15, 1.),
        (32, 31, 2.),
        (47, 57, 4.),
        (129, 139, 10.),
        (391, 33, 40.),
        (8192, 1, 40.),
        (1, 8192, 40.),
        (1919, 1079, 40.),
    ] {
        let grade = SharpenGrade::new(gain).unwrap();
        let pass = EffectGpuSpatialPass::Sharpen { grade };
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
        let mut cpu: Vec<_> = (0..width * height)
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
        cpu[0] = [12., -11., 7., 0.];
        let source = upload(&context, &cpu, width, height);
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
        assert!(sharpen_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grade
        ));
        assert_eq!(actual.len(), cpu.len());
        let mut max = 0f32;
        for (i, (p, q)) in cpu.iter().zip(&actual).enumerate() {
            assert_eq!(p[3], q[3]);
            if p[3] == 0. || gain == 0. {
                assert_eq!(p, q);
            }
            for c in 0..4 {
                let error = (p[c] - q[c]).abs();
                assert!(
                    error <= 1e-4,
                    "{width}x{height} {gain} at {i}: {p:?} vs {q:?}"
                );
                max = max.max(error);
            }
        }
        eprintln!("sharpen raw {width}x{height} gain={gain} with readback {elapsed:?}: {max:e}");
    }
}
