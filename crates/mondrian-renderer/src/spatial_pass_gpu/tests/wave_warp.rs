use super::*;
use mondrian_effects::{wave_warp_frame_f32, WavePin, WaveQuality, WaveType, WaveWarpGrade};

#[test]
fn gpu_wave_warp_preserves_cells_and_subpixels_at_extreme_displacements() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wave warp");
    let executor = EffectSpatialGpu::new(&context.device);
    let compare = |width: u32, height: u32, grade: WaveWarpGrade| {
        let mut expected: Vec<_> = (0..width * height)
            .map(|i| {
                let v = (i * 71 % 173) as f32 / 172.;
                [
                    v * 3. - 1.,
                    0.4 - v,
                    1.7 - v,
                    [0., 1., 0.125, 1. / 65535., 1., 0.][i as usize % 6],
                ]
            })
            .collect();
        let source = upload(&context, &expected, width, height);
        let scratch = scratch(&context, width, height, 1);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let result = executor
            .record(
                &context.device,
                &mut encoder,
                &EffectGpuSpatialPass::WaveWarp { grade },
                &source,
                &scratch,
                width,
                height,
            )
            .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &result, width, height);
        assert!(wave_warp_frame_f32(
            &mut expected,
            width as usize,
            height as usize,
            grade
        ));
        assert_eq!(actual.len(), expected.len());
        let mut peak = 0f32;
        for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
            for c in 0..4 {
                let delta = (a[c] - b[c]).abs();
                assert!(
                    delta <= 1e-4,
                    "{width}x{height} {grade:?} pixel {i} channel {c}: {a:?} CPU {b:?}"
                );
                peak = peak.max(delta);
            }
        }
        eprintln!(
            "wave raw {width}x{height} {:?} {:?}: {peak:e}",
            grade.wave_type(),
            grade.quality()
        );
    };
    for (k, kind) in WaveType::ALL.into_iter().enumerate() {
        for (q, quality) in WaveQuality::ALL.into_iter().enumerate() {
            let grade = WaveWarpGrade::new(
                kind,
                [-13.79, 32000., -32000.][q],
                [1.03125, 7., 32000.][q],
                [311.5, 89.999, 227.][q],
                [0.3, 0.5, 0.][q],
                WavePin::ALL[(k + q) % 9],
                quality,
            )
            .unwrap();
            compare(137, 67, grade);
        }
    }
    for (i, kind) in [
        WaveType::Square,
        WaveType::Noise,
        WaveType::SmoothNoise,
        WaveType::Circle,
    ]
    .into_iter()
    .enumerate()
    {
        let (w, h, angle) = [
            (8192, 1, 90.),
            (1, 8192, 0.),
            (8192, 1, 270.),
            (1, 8192, 180.),
        ][i];
        compare(
            w,
            h,
            WaveWarpGrade::new(kind, 19.125, 1., angle, 0., WavePin::None, WaveQuality::Low)
                .unwrap(),
        );
    }
    for phase in [-1234.75, 134217728.125] {
        for kind in [WaveType::Noise, WaveType::SmoothNoise, WaveType::Square] {
            compare(
                131,
                133,
                WaveWarpGrade::new(kind, 8., 1., 45., phase, WavePin::None, WaveQuality::High)
                    .unwrap(),
            );
        }
    }
    for phase in [1e-12, 1e-7, 0.0625, 0.99999994] {
        compare(
            113,
            71,
            WaveWarpGrade::new(
                WaveType::Circle,
                -4.5,
                8.,
                90.,
                phase,
                WavePin::Center,
                WaveQuality::Low,
            )
            .unwrap(),
        );
    }
    compare(
        7,
        9,
        WaveWarpGrade::new(
            WaveType::Sine,
            0.,
            1.,
            90.,
            0.,
            WavePin::None,
            WaveQuality::High,
        )
        .unwrap(),
    );
}
