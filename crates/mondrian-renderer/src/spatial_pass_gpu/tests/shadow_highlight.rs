use super::*;
use mondrian_core::WorkingColorSpace;
use mondrian_effects::{
    shadow_highlight_frame_f32, ShadowHighlightGrade, ShadowHighlightParameters,
};

fn fixture(i: u32) -> [f32; 4] {
    match i % 71 {
        3 => [2., 1., -0.25, 0.5],
        4 => [2., 1., 0.5, 0.],
        5 => [f32::NAN, 0.1, 0., 1.],
        6 => [0.9, f32::INFINITY, 1., 1.],
        7 => [-0.4, 0.07, -0.11, 0.25],
        8 => [4., 1., 0., 0.00001],
        9 => [f32::MAX, 0.3, 0.4, 1.],
        10 => [0.; 4],
        11 => [0.5, 0.5, 0.5, 0.5],
        12 => [0.5, 0.5, 0.5, f32::INFINITY],
        _ => [
            ((i * 47) % 557) as f32 / 555.,
            ((i * 81) % 256) as f32 / 410.,
            ((i * 13) % 299) as f32 / 273. - 0.1,
            0.7,
        ],
    }
}

#[test]
fn shadow_highlight_matches_uncomposited_masks_overflow_and_halfway_means() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
    ));
    let executor = EffectSpatialGpu::new(&context.device);
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::AcesCg,
        WorkingColorSpace::LinearP3D65,
    ] {
        for (index, (w, h)) in [
            (1, 1),
            (137, 1),
            (1, 177),
            (254, 64),
            (259, 73),
            (513, 131),
            (8192, 5),
            (3, 4096),
        ]
        .into_iter()
        .enumerate()
        {
            // Case 4 includes a halfway vertical average at index 13,996.
            // The red input is f32::MAX, so one ULP of gain error is visible.
            let controls = ShadowHighlightParameters {
                auto_amounts: index >= 5,
                shadow_amount: 87.,
                highlight_amount: if index == 1 { 0. } else { 73. },
                shadow_tonal_width: if index % 4 == 1 { 0. } else { 89. },
                highlight_tonal_width: if index % 7 == 2 { 0. } else { 65. },
                shadow_radius: if index % 4 == 0 { 1.5 } else { 100. },
                highlight_radius: if index % 3 == 0 { 100. } else { 13. },
                color_correction: 80.,
                midtone_contrast: -82.,
                black_clip: if index % 5 == 0 { 0. } else { 7.7 },
                white_clip: if index % 3 == 1 { 24. } else { 2. },
                blend_with_original: if index % 3 == 2 { 14. } else { 0. },
                ..Default::default()
            };
            let grade = ShadowHighlightGrade::new(controls, space).unwrap();
            let mut pixels: Vec<_> = (0..w * h).map(fixture).collect();
            let src = upload(&context, &pixels, w, h);
            let dst = scratch(&context, w, h, 1);
            let pass = EffectGpuSpatialPass::ShadowHighlight { grade };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
            let mut encoder = context.device.create_command_encoder(&Default::default());
            let result =
                executor.record(&context.device, &mut encoder, &pass, &src, &dst, w, h).unwrap();
            assert_eq!(result, dst[0]);
            context.queue.submit(Some(encoder.finish()));
            let actual = readback(&context, &result, w, h);
            let changed =
                shadow_highlight_frame_f32(&mut pixels, w as usize, h as usize, &grade).unwrap();
            assert!(changed || index == 0);
            assert_eq!(pixels.len(), actual.len());
            for (i, (cpu, gpu)) in pixels.iter().zip(&actual).enumerate() {
                assert_eq!(cpu[3].to_bits(), gpu[3].to_bits());
                if cpu[3] <= 0. || !cpu.iter().all(|v| v.is_finite()) {
                    assert_eq!(cpu.map(f32::to_bits), gpu.map(f32::to_bits));
                } else {
                    assert!(
                        (0..3).all(|c| (cpu[c] - gpu[c]).abs() <= 1e-4),
                        "{space:?} case {index} pixel {i}: {cpu:?} vs {gpu:?}"
                    );
                }
            }
        }
    }
}
