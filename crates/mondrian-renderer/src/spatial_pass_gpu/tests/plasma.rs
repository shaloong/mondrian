use super::*;
use mondrian_effects::{plasma_frame_f32, PlasmaGrade, PlasmaParameters};

#[test]
fn gpu_plasma_matches_raw_straight_channels_including_far_periods_and_zero_coverage() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for plasma parity");
    let executor = EffectSpatialGpu::new(&context.device);
    let compare = |width: u32, height: u32, params: PlasmaParameters| {
        let grade = PlasmaGrade::new(params).unwrap();
        let textures = scratch(&context, width, height, 2);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let output = executor
            .record(
                &context.device,
                &mut encoder,
                &EffectGpuSpatialPass::Plasma {
                    controls: Box::new(grade.gpu_controls()),
                    sampling: Some(mondrian_core::ImageSampling::UNIT_SQUARE),
                },
                &textures[0],
                &textures[1..],
                width,
                height,
            )
            .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &output, width, height);
        let mut expected = vec![[0.; 4]; (width * height) as usize];
        assert!(plasma_frame_f32(width as usize, height as usize, &grade, &mut expected).unwrap());
        assert_eq!(actual.len(), expected.len());
        let mut peak = 0f32;
        for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
            for c in 0..4 {
                let error = (a[c] - b[c]).abs();
                assert!(
                    error <= 1e-4 && (0.0..=1.).contains(&a[c]),
                    "{width}x{height} index {i} channel {c} GPU {a:?} CPU {b:?} {params:?}"
                );
                peak = peak.max(error);
            }
        }
        eprintln!(
            "plasma raw {width}x{height} op {} depth {}: {peak:e}",
            params.operation, params.depth
        );
        actual[0]
    };
    compare(4096, 2160, PlasmaParameters::default());
    for (w, h, par) in [(33, 24, 1.5), (1, 1, 0.25), (121, 90, 1.25)] {
        let first = compare(
            79,
            53,
            PlasmaParameters {
                aperture: Some(mondrian_effects::GeneratorAperture::new(w, h, par).unwrap()),
                ..Default::default()
            },
        );
        if w < 79 {
            assert_eq!(first, [0.; 4]);
        }
    }
    for operation in 0..=4 {
        let mut params = PlasmaParameters {
            phase: -7.1167,
            alpha_phase: 2.375,
            depth: i64::from(operation),
            operation,
            scale: 0.05,
            ..Default::default()
        };
        for (i, c) in params.circles.iter_mut().enumerate() {
            c.profile = i as u8 + 1;
            c.scale = [0.05, 0.061, 1.6, 8.][i];
            c.center = [
                [-2., 2., 0.],
                [1.985, -1.133, 0.],
                [0.33, 0.61, 0.],
                [0.51, 0.47, 0.],
            ][i];
        }
        compare(113, 129, params);
        for c in &mut params.circles {
            c.profile = 1 + (operation % 2);
            c.scale = 0.05;
        }
        compare(8192, 1, params);
        compare(1, 8192, params);
    }
    let mut params = PlasmaParameters { alpha_phase: 0.5, ..Default::default() };
    for c in &mut params.circles {
        c.weight = 0.;
    }
    let hidden = compare(1, 1, params);
    assert_eq!(hidden[3], 0.);
    assert!(hidden[0] > 0.9);
    params.alpha_phase += 1e-6;
    let faint = compare(3, 2, params);
    assert!(faint[3] > 0. && faint[3] < 1e-10);
}
