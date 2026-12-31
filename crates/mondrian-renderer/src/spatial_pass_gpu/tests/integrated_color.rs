use super::*;
use mondrian_core::WorkingColorSpace;
use mondrian_effects::{
    integrated_color_frame_f32, IntegratedColorGrade, IntegratedColorLook,
    IntegratedColorParameters,
};

fn probes() -> Vec<(IntegratedColorParameters, u32, u32)> {
    let all = IntegratedColorParameters {
        high_dynamic_range: true,
        basic_hdr_white: 200.0,
        white_balance: [0.9, 0.85, 0.75, 1.0],
        temperature: 35.0,
        tint: -20.0,
        basic_saturation: 130.0,
        exposure: 0.35,
        contrast: 25.0,
        highlights: 20.0,
        shadows: -10.0,
        whites: 15.0,
        blacks: -12.0,
        hdr_specular: 40.0,
        look: IntegratedColorLook::WarmFilm,
        look_intensity: 120.0,
        faded_film: 20.0,
        creative_sharpen: 40.0,
        vibrance: 25.0,
        creative_saturation: 120.0,
        tint_balance: 15.0,
        hsl_set_color: [0.8, 0.1, 0.1, 1.0],
        hsl_add_color: [0.1, 0.8, 0.1, 1.0],
        hsl_remove_color: [0.1, 0.1, 0.8, 1.0],
        hsl_show_mask: false,
        hsl_invert_mask: false,
        hsl_denoise: 30.0,
        hsl_blur: 40.0,
        hsl_correction_temperature: 15.0,
        hsl_correction_tint: -10.0,
        hsl_correction_contrast: 20.0,
        hsl_correction_sharpen: 25.0,
        hsl_correction_saturation: 115.0,
        vignette_amount: -1.25,
        vignette_midpoint: 45.0,
        vignette_roundness: 20.0,
        vignette_feather: 35.0,
    };
    let point = IntegratedColorParameters {
        creative_sharpen: 0.,
        hsl_denoise: 0.,
        hsl_blur: 0.,
        hsl_correction_sharpen: 0.,
        ..all
    };
    let key = IntegratedColorParameters {
        hsl_set_color: [0.8, 0.2, 0.2, 0.],
        hsl_show_mask: true,
        ..Default::default()
    };
    let mut cases = vec![
        (all, 97, 67),
        (point, 71, 79),
        (
            IntegratedColorParameters {
                hsl_show_mask: true,
                hsl_invert_mask: true,
                hsl_blur: 1000.,
                ..all
            },
            127,
            51,
        ),
        (
            IntegratedColorParameters { hsl_show_mask: true, hsl_blur: 0., ..all },
            5,
            4,
        ),
        (
            IntegratedColorParameters { hsl_denoise: 0., hsl_blur: 1., ..all },
            1,
            17,
        ),
        (
            IntegratedColorParameters {
                creative_sharpen: 0.,
                hsl_blur: 0.,
                hsl_denoise: 0.,
                ..all
            },
            17,
            1,
        ),
        (
            IntegratedColorParameters { creative_sharpen: -100., ..point },
            37,
            13,
        ),
        (
            IntegratedColorParameters { hsl_correction_sharpen: 100., ..Default::default() },
            51,
            39,
        ),
        (
            IntegratedColorParameters { hsl_set_color: [0.5, 0.5, 0.5, 1.], ..key },
            47,
            19,
        ),
        (key, 111, 13),
        (
            IntegratedColorParameters {
                vignette_amount: 3.,
                vignette_roundness: -100.,
                vignette_midpoint: 50.,
                vignette_feather: 0.,
                ..Default::default()
            },
            98,
            98,
        ),
        (
            IntegratedColorParameters {
                vignette_amount: 5.,
                vignette_roundness: 100.,
                vignette_midpoint: 50.,
                vignette_feather: 0.,
                ..Default::default()
            },
            82,
            82,
        ),
        (
            IntegratedColorParameters {
                vignette_amount: -5.,
                vignette_roundness: 17.5,
                vignette_midpoint: 40.,
                vignette_feather: 0.001,
                ..Default::default()
            },
            8192,
            7,
        ),
        (
            IntegratedColorParameters {
                exposure: 7.,
                high_dynamic_range: true,
                hdr_specular: 120.,
                contrast: 45.,
                ..Default::default()
            },
            73,
            21,
        ),
    ];
    for look in [
        IntegratedColorLook::CoolFilm,
        IntegratedColorLook::FadedMatte,
        IntegratedColorLook::HighContrast,
        IntegratedColorLook::BleachBypass,
        IntegratedColorLook::Monochrome,
        IntegratedColorLook::TealOrange,
    ] {
        cases.push((IntegratedColorParameters { look, ..all }, 37, 61));
    }
    cases
}
fn patterns(w: u32, h: u32) -> Vec<[f32; 4]> {
    (0..w * h)
        .map(|i| {
            let x = i % w;
            let y = i / w;
            match i % 29 {
                0 => [0.6, 0.1, 0.2, 0.],
                1 => [f32::NAN, -0.5, 2., 1.],
                2 => [0.2, 0.3, 0.7, f32::INFINITY],
                3 => [1.65, -0.07, 0.8, 0.5],
                4 => [0.7, 0.3, 1.2, 0.00001],
                5 => [0.50005, 0.49995, 0.49995, 1.],
                6 => [0.50004995, 0.49995005, 0.49995005, 1.],
                7 => [0.8, 0.2, 0.202, 0.625],
                8 => [0.8, 0.202, 0.2, 0.3],
                9 => [0.8, 0.2, 0.2, 0.8],
                10 => [0.35, 0.25, 0.45, -0.1],
                _ => [
                    x as f32 / (w as f32),
                    y as f32 / (h as f32),
                    ((i * 17) % 47) as f32 / 35. - 0.15,
                    0.5,
                ],
            }
        })
        .collect()
}

#[test]
fn gpu_integrated_color_matches_uncomposited_float_pixels_in_every_working_space() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "{adapter:?}"
    );
    let executor = EffectSpatialGpu::new(&context.device);
    for space in [
        WorkingColorSpace::LinearRec709,
        WorkingColorSpace::LinearP3D65,
        WorkingColorSpace::LinearRec2020,
        WorkingColorSpace::AcesCg,
    ] {
        let mut peak = 0.0_f32;
        for (index, (params, width, height)) in probes().into_iter().enumerate() {
            let grade = IntegratedColorGrade::new(params, space).unwrap();
            let pass = EffectGpuSpatialPass::IntegratedColor { grade: grade.into() };
            assert_eq!(EffectSpatialGpu::texture_pass_count(&pass), Ok(0));
            let mut reference = patterns(width, height);
            if params.exposure == 7.0 {
                reference[12] = [f32::MAX, 1., 2., 0.5];
            }
            let source = upload(&context, &reference, width, height);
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
            assert!(integrated_color_frame_f32(
                &mut reference,
                width as usize,
                height as usize,
                &grade
            ));
            assert_eq!(actual.len(), reference.len());
            for (i, (cpu, gpu)) in reference.iter().zip(&actual).enumerate() {
                assert_eq!(cpu[3].to_bits(), gpu[3].to_bits());
                if cpu[3] <= 0. || !cpu.iter().all(|v| v.is_finite()) {
                    assert_eq!(cpu.map(f32::to_bits), gpu.map(f32::to_bits));
                    continue;
                }
                for c in 0..3 {
                    let diff = (cpu[c] - gpu[c]).abs();
                    assert!(
                        diff <= 1e-4,
                        "{space:?} case {index} pixel {i}: {cpu:?} vs {gpu:?}"
                    );
                    peak = peak.max(diff);
                }
            }
        }
        eprintln!("Integrated grade {adapter:?}, {space:?} maximum absolute error {peak:e}");
    }
}
