use super::*;
use mondrian_effects::{
    apply_luma_key_matte_rgba_f32_controlled, luma_key_level, GpuMatteSelection,
    LumaKeyMattePrepared, LumaKeyType,
};

#[test]
fn gpu_luma_key_matches_exact_predicates_and_signed_euclidean_edges() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for luma key");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    let executor = EffectSpatialGpu::new(&context.device);
    let boundary = [0.31415927, 0.7182818, -0.201255];
    let code = 255. * luma_key_level(boundary);
    let scenarios = [
        (1, 1, 0., false),
        (257, 1, 0., false),
        (1, 257, 0.5, false),
        (17, 15, 1.25, false),
        (16, 16, -1.25, false),
        (39, 53, 4.625, false),
        (4097, 3, -5., false),
        (5, 7, 5., true),
        (31, 33, 5., false),
    ];
    for kind in [
        LumaKeyType::Darker,
        LumaKeyType::Brighter,
        LumaKeyType::Similar,
        LumaKeyType::Dissimilar,
    ] {
        for (width, height, thin, flat) in scenarios {
            let prepared = LumaKeyMattePrepared::new(kind, f64::from(code), 0., thin).unwrap();
            let mut pixels: Vec<_> = (0..width * height)
                .map(|index| {
                    let [r, g, b] = boundary;
                    if flat {
                        return [r, g, b, 1.];
                    }
                    match index % 13 {
                        0 => [r, g, b, 1.],
                        1 => [r, g.next_up(), b, 0.5],
                        2 => [r, g.next_down(), b, 0.25],
                        3 => [r, g, b, 0.],
                        4 => [2., -0.25, 1.5, 1e-21],
                        5 => [-0.375, 0.9, 1., 0.8],
                        _ if index % 127 < 64 => [1., 1., 1., 1.],
                        _ => [0., 0., 0., 1.],
                    }
                })
                .collect();
            let source = upload(&context, &pixels, width, height);
            let targets = scratch(&context, width, height, 1);
            let mut encoder = context.device.create_command_encoder(&Default::default());
            executor
                .record_key_matte(
                    &context.device,
                    &mut encoder,
                    &source,
                    &targets[0],
                    &GpuMatteSelection::LumaKey(prepared),
                    None,
                )
                .unwrap();
            context.queue.submit(Some(encoder.finish()));
            let actual = readback(&context, &targets[0], width, height);
            apply_luma_key_matte_rgba_f32_controlled(
                &mut pixels,
                width as usize,
                height as usize,
                &prepared,
                &mut || Ok::<(), std::convert::Infallible>(()),
            )
            .unwrap();
            assert_eq!(actual.len(), pixels.len());
            for (index, (expected, pixel)) in pixels.iter().zip(&actual).enumerate() {
                assert_eq!(&pixel[..3], &[0.; 3]);
                if thin == 0. || flat {
                    assert_eq!(pixel, expected, "{kind:?} pixel {index}");
                }
                assert!(
                    (pixel[3] - expected[3]).abs() <= 1e-4,
                    "{prepared:?} {width}×{height} pixel {index}: {pixel:?} vs {expected:?}"
                );
            }
        }
    }
}
