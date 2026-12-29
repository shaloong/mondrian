use super::*;
use mondrian_effects::{
    lens_distortion_frame_f32, LensDistortionDirection as Direction, LensDistortionGrade,
    LensDistortionResize as Resize,
};

#[test]
fn gpu_lens_distortion_projects_extreme_fields_without_reversing_the_radius() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for lens distortion");
    let executor = EffectSpatialGpu::new(&context.device);
    let compare = |width: u32, height: u32, grade: LensDistortionGrade| {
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
                &EffectGpuSpatialPass::LensDistortion { grade },
                &source,
                &scratch,
                width,
                height,
            )
            .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(&context, &result, width, height);
        assert!(lens_distortion_frame_f32(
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
        eprintln!("lens raw {width}x{height} {grade:?}: {peak:e}");
    };
    for (i, axis) in Direction::ALL.into_iter().enumerate() {
        for (j, resize) in Resize::ALL.into_iter().enumerate() {
            for invert in [false, true] {
                compare(
                    139,
                    73,
                    LensDistortionGrade::new(
                        [33.25, 97., 151.5][i],
                        invert,
                        axis,
                        [[69., 36.], [51.25, 40.875], [-16.0625, 30.5], [110., 89.]][j],
                        j % 2 == 0,
                        resize,
                    )
                    .unwrap(),
                );
            }
        }
    }
    for invert in [false, true] {
        for (w, h, fov, centre) in [
            (8192, 1, 145., [4095.5, 0.]),
            (1, 8192, 180., [0., 4095.5]),
            (1, 1, 85., [0., 0.]),
            (141, 69, 0.0001, [1e6, -1e6]),
            (80, 41, 0., [19., 3.]),
            (251, 145, 180., [125., 72.]),
            (1920, 1080, 140., [959.5, 539.5]),
        ] {
            compare(
                w,
                h,
                LensDistortionGrade::new(
                    fov,
                    invert,
                    Direction::Horizontal,
                    centre,
                    true,
                    Resize::None,
                )
                .unwrap(),
            );
        }
    }
}
