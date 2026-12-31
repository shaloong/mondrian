use super::*;
use mondrian_effects::dense_flow::{Direction, Unavailable};

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn verification_pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("flow.verify"),
        source: wgpu::ShaderSource::Wgsl(
            concat!(
                include_str!("../spatial_pass_gpu/rounded_f32.wgsl"),
                include_str!("shared.wgsl"),
                include_str!("warp.wgsl"),
                include_str!("verify.wgsl")
            )
            .into(),
        ),
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("flow.verify"),
        layout: None,
        module: &shader,
        entry_point: Some("verify_warp"),
        compilation_options: Default::default(),
        cache: None,
    })
}

fn verify_warp(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &wgpu::ComputePipeline,
    textures: [&wgpu::Texture; 2],
    field: &Field,
    images: [&[[f32; 4]]; 2],
    plan: &FlowPlan,
) -> f32 {
    let w = textures[0].width();
    let h = textures[0].height();
    let size = u64::from(w) * u64::from(h) * 64;
    let gpu = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let views = textures.map(|t| t.create_view(&Default::default()));
    let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            entry(0, wgpu::BindingResource::TextureView(&views[0])),
            entry(1, wgpu::BindingResource::TextureView(&views[1])),
            entry(2, field.buffer.as_entire_binding()),
            entry(3, gpu.as_entire_binding()),
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 2);
    }
    encoder.copy_buffer_to_buffer(&gpu, 0, &readback, 0, Some(size));
    queue.submit(Some(encoder.finish()));
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device
        .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
        .unwrap();
    let data = slice.get_mapped_range().unwrap();
    let actual: &[[f32; 8]] = bytemuck::cast_slice(&data);
    let pair = plan.estimate(images[0], images[1], LUMA, plan.peak_bytes(), || false).unwrap();
    let mut maximum = 0f32;
    for (n, sample) in actual.iter().enumerate() {
        let direction = if n < images[0].len() {
            Direction::Forward
        } else {
            Direction::Backward
        };
        let p = [n as u32 % w, n as u32 / w % h];
        let mut expected = [0.; 8];
        match pair.warp(direction, p) {
            Ok((motion, pixel)) => {
                expected[..2].copy_from_slice(&motion.displacement);
                expected[2] = motion.confidence;
                expected[4..].copy_from_slice(&pixel);
            }
            Err(reason) => {
                expected[3] = match reason {
                    Unavailable::Cut => 1.,
                    Unavailable::Outside => 2.,
                    Unavailable::Ambiguous => 3.,
                    Unavailable::Occluded => 4.,
                }
            }
        }
        for (&a, &b) in sample.iter().zip(&expected) {
            let error = (a - b).abs();
            assert!(
                error <= 1e-4,
                "at {p:?} {direction:?}: {sample:?} vs {expected:?}"
            );
            maximum = maximum.max(error);
        }
    }
    maximum
}

#[test]
fn dense_flow_preflight_accounts_for_reusable_scratch_and_separate_fields() {
    let mut limits = wgpu::Limits::default();
    let p = FlowPlan::new([4096, 2160], 100).unwrap();
    let d = DevicePlan::new(&p, &limits).unwrap();
    assert_eq!(d.budget.dispatches, 26);
    let regularized =
        p.with_smoothing(mondrian_effects::dense_flow::FlowSmoothing::new(500., 500., 5).unwrap());
    let smooth = DevicePlan::new(&regularized, &limits).unwrap();
    assert_eq!(smooth.budget.dispatches, 36);
    assert_eq!(smooth.budget.field_bytes, d.budget.field_bytes);
    assert_eq!(smooth.budget.scratch_bytes, d.budget.scratch_bytes);
    assert_eq!(d.budget.field_bytes, p.retained_bytes() + 32);
    assert_eq!(
        d.budget.scratch_bytes,
        d.guides + d.coarse + STATS_BYTES + 6 * 96
    );
    limits.max_storage_buffer_binding_size = d.guides - 1;
    assert!(DevicePlan::new(&p, &limits).is_none());
    limits.max_storage_buffer_binding_size = d.guides;
    assert!(DevicePlan::new(&p, &limits).is_some());
    limits.max_storage_buffers_per_shader_stage = 3;
    assert!(DevicePlan::new(&p, &limits).is_none());
}

#[test]
fn hardware_dense_flow_obeys_visibility_and_both_warp_directions() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical device for motion analysis");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let device = &context.device;
    let queue = &context.queue;
    let pipeline = verification_pipeline(device);
    let gpu = DenseFlowGpu::default();
    let [w, h] = [97u32, 71u32];
    use mondrian_effects::dense_flow::{FlowAlgorithm, FlowSmoothing};
    let regularized = FlowSmoothing::new(500., 1800., 3).unwrap();
    for (algorithm, smoothing) in [
        (FlowAlgorithm::PyramidalBlock, FlowSmoothing::default()),
        (
            FlowAlgorithm::TranslationLucasKanade,
            FlowSmoothing::default(),
        ),
        (FlowAlgorithm::PyramidalBlock, regularized),
        (FlowAlgorithm::TranslationLucasKanade, regularized),
    ] {
        let plan = FlowPlan::with_algorithm([w, h], 75, algorithm)
            .unwrap()
            .with_smoothing(smoothing);
        let layout = DevicePlan::new(&plan, &device.limits()).unwrap();
        let mut ws = layout.workspace(device, LUMA).unwrap();
        let make = |f: f32| {
            (0..w * h)
                .map(|i| {
                    if f < 0. {
                        return [0.; 4];
                    }
                    let x = (i % w) as f32 - 2.375 * f;
                    let y = (i / w) as f32 + 1.5 * f;
                    let value = 0.5
                        + 0.15 * (x * 0.67 + y * 0.15).sin()
                        + 0.15 * (x * 0.19 - y * 0.47).sin()
                        + 0.1 * (x * 0.32 + y * 0.29).cos()
                        + 0.08 * (x * 0.89 - y * 0.76).cos();
                    [
                        value,
                        2. * value - 0.25,
                        value * 3.,
                        if x < 8. {
                            0.
                        } else if x < 32. {
                            0.25
                        } else {
                            1.
                        },
                    ]
                })
                .collect::<Vec<[f32; 4]>>()
        };
        let upload = |data: &[[f32; 4]]| {
            device.create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba32Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::default(),
                bytemuck::cast_slice(data),
            )
        };
        let first = make(0.);
        let second = make(1.);
        let blank = make(-1.);
        let pair = plan.estimate(&first, &second, LUMA, plan.peak_bytes(), || false).unwrap();
        let available = (0..w * h)
            .filter(|&i| pair.motion(Direction::Forward, [i % w, i / w]).is_ok())
            .count();
        assert!(available > first.len() / 2);
        assert!(plan
            .estimate(&first, &blank, LUMA, plan.peak_bytes(), || false)
            .unwrap()
            .is_cut());
        let frames = [upload(&first), upload(&second), upload(&blank)];
        let mut encoder = device.create_command_encoder(&Default::default());
        let cut = gpu
            .record(
                device,
                &mut encoder,
                &mut ws,
                [&frames[0], &frames[2]],
                None,
                || false,
            )
            .unwrap();
        let valid = gpu
            .record(
                device,
                &mut encoder,
                &mut ws,
                [&frames[0], &frames[1]],
                None,
                || false,
            )
            .unwrap();
        queue.submit(Some(encoder.finish()));
        for (other, field, image) in [(2, cut, &blank), (1, valid, &second)] {
            verify_warp(
                device,
                queue,
                &pipeline,
                [&frames[0], &frames[other]],
                &field,
                [&first, image],
                &plan,
            );
        }
    }
}
