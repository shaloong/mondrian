use super::*;
use mondrian_core::Color;
use mondrian_effects::{GpuMatteSelection, PreparedChromaKey, PreparedChromaKeyWorkbook};

#[test]
fn gpu_chroma_key_raw_selection_and_closed_mask_agree_including_hidden_rgb() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for chroma key");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
    ));
    let executor = EffectSpatialGpu::new(&context.device);
    let (width, height) = (4097, 3);
    let green = Color::from_hex(0x00ff00);
    let mixed = Color::from_hex(0x65a443);
    // A rounded reciprocal alone puts this sample one ULP beyond its
    // own zero-width selection. Exercise the final rounding decision.
    let boundary = Color::from_hex(0x668613);
    let samples = [
        [0., 1., 0., 0.],
        [0., 0.35, 0., 1e-20],
        [0., 1., 0., 0.25],
        [-1., 0.8, 0.2, 0.5],
        [0., 4., 0., 1.],
        [0., 0., 0., 1.],
        [0., 1e-8, 0., 1.],
        [0., 1e-8f32.next_up(), 0., 1.],
        [1., 0., 0., 1.],
        [1.5, 0.1, -0.2, 0.75],
        [mixed.r, mixed.g, mixed.b, 1.],
        [boundary.r, boundary.g, boundary.b, 1.],
        [f32::MAX, f32::MAX, f32::MAX, 0.5],
    ];
    let pixels: Vec<_> = (0..width * height).map(|i| samples[i as usize % samples.len()]).collect();
    let input = upload(&context, &pixels, width, height);
    let target = scratch(&context, width, height, 1);
    for (color, similarity, blend, threshold, cutoff) in [
        (green, 0.2, 0.1, 0., 0.),
        (green, 0., 0., 127.5, 0.),
        (mixed, 0., 0., 0., 0.),
        (boundary, 0., 0., 0., 0.),
        (green, 0.2, 0.3, 255., 0.),
        (green, 0.2, 0.1, 0., 255.),
        (green, 0.2, 0.1, 200., 190.),
    ] {
        let legacy = PreparedChromaKey::new(color, similarity, blend).unwrap();
        let modern =
            PreparedChromaKeyWorkbook::new(color, similarity, blend, threshold, cutoff, "none")
                .unwrap();
        for (producer, apply) in [
            (GpuMatteSelection::ChromaKey(legacy), None),
            (GpuMatteSelection::ChromaKey(legacy), Some(false)),
            (GpuMatteSelection::ChromaKeyWorkbook(modern), None),
            (GpuMatteSelection::ChromaKeyWorkbook(modern), Some(true)),
        ] {
            let mut encoder = context.device.create_command_encoder(&Default::default());
            executor
                .record_key_matte(
                    &context.device,
                    &mut encoder,
                    &input,
                    &target[0],
                    &producer,
                    apply,
                )
                .unwrap();
            context.queue.submit(Some(encoder.finish()));
            let actual = readback(&context, &target[0], width, height);
            assert_eq!(actual.len(), pixels.len());
            let mut peak = 0f32;
            for (&pixel, &result) in pixels.iter().zip(&actual) {
                let [r, g, b, a] = pixel;
                let selection = if matches!(producer, GpuMatteSelection::ChromaKey(_)) {
                    legacy.matte([r, g, b])
                } else {
                    modern.selection(pixel)
                };
                let alpha = match apply {
                    None => {
                        assert_eq!(result[..3], [0.; 3]);
                        selection
                    }
                    Some(invert) => {
                        assert_eq!(result[..3], pixel[..3]);
                        a * if invert { 1. - selection } else { selection }
                    }
                };
                let error = (result[3] - alpha).abs();
                assert!(
                    error <= 1e-4,
                    "{producer:?} at {pixel:?} got {result:?}, expected alpha {alpha}"
                );
                peak = peak.max(error);
            }
            eprintln!("chroma key {apply:?} {width}x{height} peak {peak:e}");
        }
    }
}
