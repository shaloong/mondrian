use super::*;
use mondrian_effects::{sphere_grid_frame_f32, SphereGridGrade};

fn compare(
    context: &crate::GpuContext,
    executor: &EffectSpatialGpu,
    [width, height]: [u32; 2],
    pixels: &[[f32; 4]],
    grades: impl IntoIterator<Item = SphereGridGrade>,
) {
    let source = upload(context, pixels, width, height);
    let dest = scratch(context, width, height, 1);
    for grade in grades {
        let mut expected = pixels.to_vec();
        sphere_grid_frame_f32(
            pixels,
            &mut expected,
            width as usize,
            height as usize,
            &grade,
        )
        .unwrap();
        let pass = EffectGpuSpatialPass::SphereGrid { grade };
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
fn sphere_grid_gpu_matches_source_driven_projection_and_stable_overlap() {
    let context = block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for projected disks");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let executor = EffectSpatialGpu::new(&context.device);
    let pattern = |i: u32| {
        let bits = i.wrapping_mul(0xdef0_1535);
        let channel = |j: u32| (((bits >> j) & 255) as f32 - 11.) / 170.;
        [
            channel(0),
            channel(8),
            channel(16),
            [0., 1e-5, 0.4, 1., 1., 0.75][(i % 6) as usize],
        ]
    };
    let source: Vec<_> = (0..31 * 29).map(pattern).collect();
    let projected = (1..=13).map(|i| {
        SphereGridGrade::new(
            3.5,
            168.,
            1 + i % 3,
            84.,
            -4.75,
            23.,
            5.1,
            1 + i % 9,
            170.3,
            i,
            1 + i % 9,
            -13.75,
        )
        .unwrap()
    });
    let regular = [1., 2., 3., 4., 5., 5.5, 7.4, 16.3].into_iter().flat_map(|pitch| {
        (1..=3).map(move |filter| {
            SphereGridGrade::new(pitch, 100., filter, -63., 0., 0., 0., 1, 0., 1, 1, 0.).unwrap()
        })
    });
    compare(
        &context,
        &executor,
        [31, 29],
        &source,
        projected.chain(regular),
    );
    let rotated = [
        (2., 100., 1, 4, 90.),
        (3., 100., 2, 1, 180.),
        (5., 100., 1, 3, -90.),
        (6., 100., 2, 4, 180.),
        (8., 100., 2, 4, 270.),
        (5.5, 124., 1, 3, -45.),
        (4.25, 124., 2, 2, -153.725),
        (7.4, 124., 3, 6, 133.6),
    ]
    .map(|(pitch, size, mode, axis, angle)| {
        SphereGridGrade::new(pitch, size, mode, 0., 0., 0., 0., 1, 0., 1, axis, angle).unwrap()
    });
    compare(&context, &executor, [31, 29], &source, rotated);
    let binary: Vec<_> = (0..31 * 23)
        .map(|i| {
            let mut c = pattern(i);
            c[3] = if i % 4 == 0 { 0. } else { 1. };
            c
        })
        .collect();
    compare(
        &context,
        &executor,
        [31, 23],
        &binary,
        [
            SphereGridGrade::new(5., 100., 1, -87., 0., -83., 5., 7, 0., 6, 7, 0.).unwrap(),
            SphereGridGrade::new(5., 100., 2, -87., 0., -83., 0., 2, 180., 1, 2, 0.).unwrap(),
        ],
    );
    compare(
        &context,
        &executor,
        [31, 29],
        &source,
        [SphereGridGrade::new(2., 100., 1, -87., 0., -83., 0., 9, 180., 8, 9, 0.).unwrap()],
    );
    let wide: Vec<_> = (0..4097 * 11).map(pattern).collect();
    compare(
        &context,
        &executor,
        [4097, 11],
        &wide,
        [
            SphereGridGrade::default(),
            SphereGridGrade::new(3.5, 168., 2, 84., -4.75, 23., 5.1, 2, 170.3, 1, 2, -13.75)
                .unwrap(),
        ],
    );

    // Source alpha encodes exactly the radial distance to the center.
    // All 2025 cells contend for one bucket, including partial workgroups.
    // The distinct RGB values expose any change to source-over ordering.
    let focused: Vec<_> = (0..45 * 45)
        .map(|i| {
            let mut color = pattern(i);
            let radius = ((i % 45) as f32 - 22.).hypot((i / 45) as f32 - 22.);
            color[3] = 0.5 - radius / 64.;
            color
        })
        .collect();
    let focus = SphereGridGrade::new(1., 170., 2, 0., 0., 0., 32., 5, 0., 1, 1, 0.).unwrap();
    compare(&context, &executor, [45, 45], &focused, [focus; 4]);
}
