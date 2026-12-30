use super::*;
use mondrian_effects::BoxBlurDirection::{Horizontal, HorizontalAndVertical as Both, Vertical};

#[test]
fn gpu_box_blur_matches_raw_coverage_at_scan_and_frame_boundaries() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for box blur");
    let executor = EffectSpatialGpu::new(&context.device);
    for (width, height, radius, iterations, direction, repeat_edge_pixels) in [
        (19, 11, 0., 50, Both, false),
        (19, 1, f32::EPSILON, 2, Vertical, true),
        (1, 1, 0.625, 3, Both, false),
        (31, 17, 0.0001, 2, Both, true),
        (33, 19, 1.5, 50, Both, true),
        (9, 73, 11.25, 7, Vertical, false),
        (191, 257, 63.875, 3, Both, false),
        (128, 131, 64., 1, Horizontal, true),
        (129, 69, 64.25, 3, Horizontal, false),
        (7, 257, 64.5, 3, Vertical, true),
        (257, 191, 68.75, 2, Both, false),
        (255, 131, 99.125, 4, Both, true),
        (513, 3, 255.25, 1, Horizontal, true),
        (513, 11, 511.75, 2, Horizontal, false),
        (513, 9, 512.75, 5, Horizontal, true),
        (513, 9, 513., 4, Horizontal, false),
        (8192, 1, 4096.5, 1, Horizontal, true),
        (1, 8192, 6000.75, 3, Vertical, false),
        (8192, 1, 30000., 1, Horizontal, false),
        (1, 8192, 30000., 1, Vertical, true),
        (1, 1, 30000., 50, Both, true),
        (11, 7, 30000., 50, Both, false),
        (257, 137, 30000., 50, Both, true),
    ] {
        let pass =
            EffectGpuSpatialPass::BoxBlur { radius, iterations, direction, repeat_edge_pixels };
        let count = EffectSpatialGpu::texture_pass_count(&pass).unwrap();
        let axes = if direction == Both { 2 } else { 1 };
        assert_eq!(
            count,
            if radius <= f32::EPSILON {
                1
            } else {
                (iterations * axes).min(2)
            }
        );
        compare_box_window(&context, &executor, width, height, pass, count);
    }
}

#[test]
fn gpu_gaussian_blur_matches_raw_fractional_windows_across_both_device_paths() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for Gaussian blur");
    let executor = EffectSpatialGpu::new(&context.device);
    for (width, height, radius, direction, repeat) in [
        (23, 9, 0., Both, 0.),
        (8, 3, 0.0002, Vertical, 1.),
        (1, 1, 0.5, Both, 0.5),
        (2, 5, 1., Both, 0.),
        (33, 4, 4.24, Horizontal, 0.25),
        (3, 37, 4.25, Vertical, 0.7),
        (255, 131, 12., Both, 1.),
        (129, 137, 192., Both, 0.375),
        (257, 131, 193.75, Horizontal, 0.25),
        (7, 257, 194., Vertical, 0.75),
        (513, 37, 201.5, Both, 0.),
        (257, 193, 260., Both, 0.625),
        (1, 8192, 6144., Vertical, 0.0625),
        (8192, 1, 12289., Horizontal, 0.125),
        (8192, 1, 30000., Horizontal, 0.),
        (1, 8192, 30000., Vertical, 1.),
        (1, 1, 30000., Both, 0.),
        (2, 3, 30000., Both, 0.),
        (177, 113, 30000., Both, 0.3),
        (257, 137, 30000., Both, 1.),
    ] {
        let grade = mondrian_effects::GaussianBlurGrade::new(radius, direction, repeat).unwrap();
        let pass = EffectGpuSpatialPass::GaussianBlur { grade };
        let count = EffectSpatialGpu::texture_pass_count(&pass).unwrap();
        assert_eq!(count, if radius <= 0.0002 { 1 } else { 2 });
        compare_box_window(&context, &executor, width, height, pass, count);
    }
}

fn compare_box_window(
    context: &crate::GpuContext,
    executor: &EffectSpatialGpu,
    width: u32,
    height: u32,
    pass: EffectGpuSpatialPass,
    count: u32,
) {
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
    if width * height == 1 {
        expected[0] = [2., 0.1, -0.5, 1. / 65535.];
    }
    let source = upload(context, &expected, width, height);
    let buffers = scratch(context, width, height, count as usize);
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
    let actual = readback(context, &result, width, height);
    match pass {
        EffectGpuSpatialPass::BoxBlur { radius, iterations, direction, repeat_edge_pixels } => {
            assert!(box_blur::box_blur_frame_f32(
                &mut expected,
                width as usize,
                height as usize,
                radius,
                iterations,
                direction,
                repeat_edge_pixels
            ))
        }
        EffectGpuSpatialPass::GaussianBlur { grade } => {
            assert!(mondrian_effects::gaussian_blur_frame_f32(
                &mut expected,
                width as usize,
                height as usize,
                grade
            ))
        }
        _ => unreachable!(),
    }
    assert_eq!(actual.len(), expected.len());
    let mut max = 0f32;
    for (i, (cpu, gpu)) in expected.iter().zip(&actual).enumerate() {
        for c in 0..4 {
            let e = (cpu[c] - gpu[c]).abs();
            assert!(
                e <= 1e-4,
                "{pass:?} {width}x{height} index {i}: {cpu:?} vs {gpu:?}"
            );
            max = max.max(e);
        }
    }
    eprintln!("{} raw {width}x{height} {pass:?}: {max:e}", pass.name());
}
