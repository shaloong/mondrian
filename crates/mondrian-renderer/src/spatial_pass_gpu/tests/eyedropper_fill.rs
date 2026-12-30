use super::*;
use mondrian_effects::{eyedropper_fill_frame_f32, AverageMode, EyedropperFillGrade};

#[test]
fn gpu_eyedropper_fill_preserves_empty_windows_and_selects_exact_order_statistics() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for eyedropper fill");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    let executor = EffectSpatialGpu::new(&context.device);
    for (width, height, point, radius, mode, preserve) in [
        (1, 19, [0., 0.], 0.5, AverageMode::Mean, false),
        (16, 1, [0., 0.], 0.5, AverageMode::Median, false),
        (17, 15, [0., 0.], 0.5, AverageMode::Mode, false),
        (15, 17, [0., 0.], 0.5, AverageMode::Luminance, true),
        (5, 1, [2., 0.], 2., AverageMode::Mode, false),
        (5, 1, [2., 0.], 2., AverageMode::Median, false),
        (16, 16, [8., 8.], 200., AverageMode::Mode, true),
        (257, 1, [128., 0.], 200., AverageMode::Mode, false),
        (19, 25, [9.5, 12.], 200., AverageMode::Mode, true),
        (23, 25, [11., 12.], 200., AverageMode::Mode, false),
        (39, 1, [12.5, 0.], 0.5, AverageMode::Median, true),
        (1, 43, [0., 5.5], 3.5, AverageMode::Luminance, false),
    ] {
        let grade = EyedropperFillGrade::new(point, radius, mode, preserve, 0.3).unwrap();
        let pass = EffectGpuSpatialPass::EyedropperFill { grade };
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
        // Two tied buckets, with the higher key first. A hidden third colour
        // contributes neither coverage nor a vote. Keep HDR in the winning mean.
        let mut cpu: Vec<_> = (0..width * height)
            .map(|i| match i % 5 {
                0 => [10., -5., 0.9, 0.],
                1 => [2., -0.125, 0.25, 0.00001],
                2 => [0.125, 0.5, 3., 0.25],
                3 => [0.125, 0.501, 1., 1.],
                _ => [4., -0., 0.251, 1.],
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
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &result, width, height);
        assert!(eyedropper_fill_frame_f32(
            &mut cpu,
            width as usize,
            height as usize,
            grade
        ));
        assert_eq!(actual.len(), cpu.len());
        let empty = point == [0., 0.];
        for (index, (expected, pixel)) in cpu.iter().zip(&actual).enumerate() {
            if empty {
                assert_eq!(expected, pixel);
            }
            for c in 0..4 {
                assert!(
                    (expected[c] - pixel[c]).abs() <= 1e-4,
                    "{grade:?} {width}×{height} pixel {index}: {pixel:?} vs {expected:?}"
                );
            }
        }
    }
}
