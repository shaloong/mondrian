use super::*;
use mondrian_effects::{equalize_frame_f32, EqualizeGrade, EqualizeMode};

#[test]
fn gpu_equalize_uses_one_global_histogram_and_preserves_hidden_samples() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for equalization");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "Equalization requires a physical GPU: {adapter:?}"
    );
    let executor = EffectSpatialGpu::new(&context.device);
    for mode in EqualizeMode::ALL {
        for (width, height, amount) in [
            (1u32, 1u32, 100.),
            (1, 513, 0.),
            (8192, 1, 100.),
            (2, 73, 100.),
            (3, 127, 100.),
            (35, 17, 37.5),
            (65, 129, 100.),
            (257, 113, 100.),
            (163, 257, 75.),
            (1919, 1079, 100.),
        ] {
            let grade = EqualizeGrade::new(mode, amount).unwrap();
            let pass = EffectGpuSpatialPass::Equalize { grade };
            assert!(EffectSpatialGpu::requires_storage_output(&pass));
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
            let mut cpu: Vec<_> = (0..width * height)
                .map(|i| {
                    let a = [1., 0., 1e-21, 1. / 65535., 0.5][i as usize % 5];
                    let v = (i * 71 % 173) as f32 / 172.;
                    match width {
                        2 => [v, 2. * v, -0.25, 0.],
                        3 => [0.2 + v * 0.0009, 0.2, 0.2, a],
                        257 => {
                            let half = (i % 255) as f32 + 0.5;
                            let tie = half / 255.;
                            [tie.next_down(), tie, tie.next_up(), a]
                        }
                        _ => [v * 3. - 1., 0.4 - v, 1.7 - v, a],
                    }
                })
                .collect();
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
            assert!(equalize_frame_f32(&mut cpu, &grade));
            assert_eq!(actual.len(), cpu.len());
            let mut max = 0f32;
            for (i, (p, q)) in cpu.iter().zip(&actual).enumerate() {
                assert_eq!(p[3], q[3]);
                if p[3] == 0. || amount == 0. {
                    assert_eq!(p, q);
                }
                for c in 0..4 {
                    let error = (p[c] - q[c]).abs();
                    assert!(
                        error <= 1e-4,
                        "{width}x{height} {grade:?} at {i}: {p:?} vs {q:?}"
                    );
                    max = max.max(error);
                }
            }
            eprintln!("equalize raw {} {elapsed:?}: {max:e}", mode.message_key());
        }
    }
}
