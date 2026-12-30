use super::*;
use mondrian_core::automation::{QualifierSample, QualifierSampleOperation, QualifierSampleSet};
use mondrian_effects::{
    apply_qualifier_keyer_rgba_f32_controlled, GpuMatteSelection, PreparedQualifierKeyer,
    QualifierGarbageMatteShape, QualifierKeyerOptions, QualifierMode, QualifierMorphOperation,
    QualifierMorphShape,
};

#[test]
fn gpu_qualifier_keyer_matches_raw_hard_cuts_guide_and_exact_structuring_elements() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for qualifier keyer");
    let adapter = context.adapter.get_info();
    assert!(
        matches!(
            adapter.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        "physical GPU required: {adapter:?}"
    );
    let executor = EffectSpatialGpu::new(&context.device);
    let space = mondrian_core::WorkingColorSpace::LinearRec709;
    let [r, g, b] = [0.31415927f32, 0.7182818, -0.201255];
    let coeff = space.luminance_coefficients();
    let l = r * coeff[0] + g * coeff[1];
    let cut = l / (1. + l);
    let samples = QualifierSampleSet::new(vec![
        QualifierSample::new([r, g, 0.], QualifierSampleOperation::Include),
        QualifierSample::new([1., 0., 0.], QualifierSampleOperation::Exclude),
    ])
    .unwrap();
    let check = |width: u32, height: u32, options: QualifierKeyerOptions<'_>| {
        let keyer = std::sync::Arc::new(PreparedQualifierKeyer::new(options, space).unwrap());
        let mut pixels: Vec<_> = (0..width * height)
            .map(|i| {
                let x = i % width;
                let y = i / width;
                if y > 1 && x > 3 && x < width - 2 {
                    let value = if x.abs_diff(72) + y.abs_diff(42) < 35 {
                        g
                    } else {
                        r
                    };
                    return [r, value, 0., 1.];
                }
                match i % 14 {
                    0 => [r, g, b, 1.],
                    1 => [r, g.next_up(), b, 1e-18],
                    2 => [r, g.next_down(), b, 0.5],
                    3 => [r, g, b, 0.],
                    4 => [0., 1., 0., 1.],
                    5 => [f32::NAN, 1., 0., 1.],
                    6 => [0., 1., f32::INFINITY, 0.5],
                    7 => [0., 1., 0., f32::NAN],
                    8 => [0., 1., 0., -0.125],
                    9 => [1., 0., 0., 1.],
                    10 => [2., 0.125, 1.25, 1.],
                    _ => [0.5, 0.65, 0.15, 0.25],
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
                &GpuMatteSelection::QualifierKeyer(keyer.clone()),
                None,
            )
            .unwrap();
        context.queue.submit(Some(encoder.finish()));
        let gpu = readback(&context, &targets[0], width, height);
        apply_qualifier_keyer_rgba_f32_controlled(
            &mut pixels,
            width as usize,
            height as usize,
            &keyer,
            &mut || Ok::<(), ()>(()),
        )
        .unwrap();
        assert_eq!(gpu.len(), pixels.len());
        for (index, (expected, actual)) in pixels.iter().zip(&gpu).enumerate() {
            for (a, b) in expected.iter().zip(actual) {
                assert!(
                    (a - b).abs() <= 1e-4,
                    "{width}x{height} {options:?} pixel {index} {actual:?} vs {expected:?}"
                );
            }
        }
    };
    let hard = QualifierKeyerOptions {
        use_hue: false,
        use_saturation: false,
        luminance_softness: 0.,
        luminance_low: cut,
        matte_preview: true,
        ..Default::default()
    };
    for luminance_low in [cut.next_down(), cut, cut.next_up()] {
        check(257, 1, QualifierKeyerOptions { luminance_low, ..hard });
    }
    for morph_shape in QualifierMorphShape::ALL {
        for (i, morph_operation) in QualifierMorphOperation::ALL.into_iter().enumerate() {
            check(
                151,
                91,
                QualifierKeyerOptions {
                    morph_shape,
                    morph_operation,
                    morph_radius: [0.5, 2.5, 4.125, 8.][i],
                    morph_iterations: 4,
                    ..hard
                },
            );
        }
    }
    let guided = QualifierKeyerOptions {
        mode: QualifierMode::ThreeDimensional,
        samples: Some(&samples),
        three_d_tolerance: 0.21,
        three_d_softness: 0.1,
        pre_filter: 0.75,
        post_filter: 0.93,
        in_out_ratio: 35.,
        garbage_matte_shape: QualifierGarbageMatteShape::Ellipse,
        garbage_matte_rotation_degrees: 90.,
        garbage_matte_softness: 0.,
        ..Default::default()
    };
    for (width, height, blur_radius) in [
        (1, 1, 2000.),
        (1, 257, 2000.),
        (4097, 3, 2000.),
        (19, 29, 0.8),
        (131, 17, 32.),
    ] {
        check(
            width,
            height,
            QualifierKeyerOptions { blur_radius, ..guided },
        );
    }
    check(
        39,
        7,
        QualifierKeyerOptions {
            white_clip: 0.,
            garbage_matte_invert: true,
            garbage_matte_width: 0.,
            ..guided
        },
    );
}
