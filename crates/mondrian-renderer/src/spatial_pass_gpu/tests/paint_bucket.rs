use super::*;
use mondrian_effects::{paint_bucket_frame_f32, PaintBucketGrade};

fn compare(
    context: &crate::GpuContext,
    executor: &EffectSpatialGpu,
    [width, height]: [u32; 2],
    pixels: &[[f32; 4]],
    grades: impl IntoIterator<Item = PaintBucketGrade>,
) {
    let source = upload(context, pixels, width, height);
    let dest = scratch(context, width, height, 1);
    for grade in grades {
        let mut expected = pixels.to_vec();
        paint_bucket_frame_f32(&mut expected, width as usize, height as usize, &grade).unwrap();
        let pass = EffectGpuSpatialPass::PaintBucket { grade };
        assert!(EffectSpatialGpu::requires_storage_output(&pass));
        assert_eq!(EffectSpatialGpu::texture_pass_count(&pass).unwrap(), 0);
        let mut encoder = context.device.create_command_encoder(&Default::default());
        let result = executor
            .record(
                &context.device,
                &mut encoder,
                &pass,
                &source,
                &dest,
                width,
                height,
            )
            .unwrap();
        assert_eq!(result, dest[0]);
        context.queue.submit(Some(encoder.finish()));
        let actual = readback(context, &result, width, height);
        assert_eq!(actual.len(), expected.len());
        for (i, (a, b)) in expected.iter().zip(&actual).enumerate() {
            for c in 0..4 {
                assert!(
                    (a[c] - b[c]).abs() <= 1e-4,
                    "{width}×{height} {grade:?} pixel {i} CPU {a:?} GPU {b:?}"
                );
            }
        }
    }
}

#[test]
fn paint_bucket_gpu_connects_four_neighbours_across_tiles_and_preserves_disconnected_islands() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for connected selection");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = EffectSpatialGpu::new(&context.device);
    let grade = |sel, tol, stroke, radius, invert, mode, preview| {
        PaintBucketGrade::new(
            [0., 0.],
            sel,
            tol,
            preview,
            stroke,
            radius,
            invert,
            [0.3, 0.9, 0.51, 0.58],
            64.,
            mode,
        )
        .unwrap()
    };
    let binary = grade(1, 0., 2, 0., 0., 2, 1.);
    for (w, h) in [(1, 1), (1, 257), (4097, 23), (127, 93)] {
        // A single snake has a path length far greater than its raster
        // diameter. A blank row separates the last island from the snake.
        let pixels: Vec<_> = (0..w * h)
            .map(|i| {
                let x = i % w;
                let y = i / w;
                let connected = y % 2 == 0 || (y % 4 == 1 && x == w - 1) || (y % 4 == 3 && x == 0);
                let selected = if h > 2 && y == h - 2 {
                    false
                } else {
                    connected
                };
                if selected {
                    [0.1, 0.3, 0.5, 0.]
                } else {
                    [0.8, 1.5, -0.3, 1.]
                }
            })
            .collect();
        compare(
            &context,
            &executor,
            [w, h],
            &pixels,
            [binary, grade(5, 0., 2, 0., 0., 2, 1.)],
        );
    }

    let checker: Vec<_> = (0..33 * 33).map(|i| [f32::from(i % 2 == 0); 4]).collect();
    compare(&context, &executor, [33, 33], &checker, [binary]);
    let (w, h) = (61u32, 53u32);
    let mut pixels: Vec<_> = (0..w * h)
        .map(|i| {
            let bits = i.wrapping_mul(0xdef01535);
            let channel = |shift: u32| ((bits >> shift & 255) as f32 - 11.) / 170.;
            [
                channel(0),
                channel(8),
                channel(16),
                ((bits >> 24) as f32) / 255.,
            ]
        })
        .collect();
    pixels[0] = [0.4, 0.3, 0.6, 1.];
    let mut grades = Vec::new();
    for sel in 1..=6 {
        for stroke in 1..=5 {
            let radius = [0., 3.2, 4.8, 1.4, 40.][usize::from(stroke - 1)];
            grades.push(grade(
                sel,
                76.5,
                stroke,
                radius,
                f32::from((sel + stroke) % 2 == 0),
                2,
                0.29,
            ));
        }
    }
    for mode in 1..=23 {
        grades.push(grade(1, 255., 2, 4.5, 0., mode, 0.));
    }
    compare(&context, &executor, [w, h], &pixels, grades);

    // Exact 8-bit ties, the two adjacent f32 samples and non-finite
    // candidates. Full preview makes classification directly observable.
    let mut ties = vec![[0.5; 4]];
    for code in 0..255 {
        let midpoint = (code as f32 + 0.5) / 255.;
        for v in [midpoint.next_down(), midpoint, midpoint.next_up()] {
            ties.push([v; 4]);
        }
    }
    ties.extend([[f32::NAN; 4], [f32::INFINITY; 4], [f32::NEG_INFINITY; 4]]);
    let dim = [ties.len() as u32, 1];
    compare(
        &context,
        &executor,
        dim,
        &ties,
        [1, 5, 6].into_iter().flat_map(|sel| {
            [0., 1., 50.5, 127.5, 255.].map(|tol| grade(sel, tol, 2, 0., 0., 2, 1.))
        }),
    );
}
