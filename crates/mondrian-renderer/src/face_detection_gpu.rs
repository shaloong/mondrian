//! Device-resident execution of a frozen face detection plan.
//!
//! One device-scoped model owns the pipelines and immutable weights. Each
//! invocation binds its own layer descriptions, shared activation arena and
//! half-open source rectangles. The consumer can read them without mapping.

use crate::{gpu_command::GpuCommandEncoder, histogram_gpu::Budget};
use mondrian_effects::face_detection::{FaceModel, FacePlan, FaceRegions, MAX_FACES};
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.face-detection";
type Step = [u32; 12];
const STEP_BYTES: u32 = size_of::<Step>() as u32;
const RESULT_BYTES: u64 = size_of::<FaceRegions>() as u64;
const _: () = assert!(MAX_FACES == 8);
// One pair of words per anchor at strides 8, 16 and 32. WebGPU rounds each
// workgroup variable (including the winner's atomic word) to 16 bytes.
const GRID_SIDE: u32 = 256;
const WORKGROUP_BYTES: u32 = (32 * 32 + 16 * 16 + 8 * 8) * 8 + 16;
const DECODE: u32 = 6;

fn grid(step: &Step) -> [u32; 2] {
    let &[kind, w, h, channels, ..] = step;
    if kind == DECODE {
        [1, 1]
    } else {
        [(w * (channels / 4)).div_ceil(8), h.div_ceil(8)]
    }
}

fn step_stride(limits: &wgpu::Limits) -> u32 {
    STEP_BYTES.next_multiple_of(limits.min_uniform_buffer_offset_alignment.max(1))
}

pub(crate) fn budget(plan: &FacePlan, limits: &wgpu::Limits) -> Option<Budget> {
    let side = plan.extent().width().max(plan.extent().height());
    if plan.extent().is_empty()
        || side > limits.max_texture_dimension_2d
        || side > u32::MAX / (2 * GRID_SIDE)
        || limits.max_bind_groups < 1
        || limits.max_bindings_per_bind_group < 5
        || limits.max_sampled_textures_per_shader_stage < 1
        || limits.max_uniform_buffers_per_shader_stage < 1
        || limits.max_storage_buffers_per_shader_stage < 3
        || limits.max_dynamic_uniform_buffers_per_pipeline_layout < 1
        || limits.max_uniform_buffer_binding_size < u64::from(STEP_BYTES)
        || limits.max_compute_workgroup_storage_size < WORKGROUP_BYTES
        || limits.max_compute_invocations_per_workgroup < 128
        || limits.max_compute_workgroup_size_x < 128
        || limits.max_compute_workgroup_size_y < 8
        || limits.max_compute_workgroup_size_z < 1
        || plan.steps().iter().any(|step| {
            step[1].max(step[2]) > GRID_SIDE
                || grid(step)
                    .into_iter()
                    .any(|n| n == 0 || n > limits.max_compute_workgroups_per_dimension)
        })
    {
        return None;
    }
    let draws = u32::try_from(plan.steps().len()).ok()?;
    let controls = draws
        .checked_sub(1)?
        .checked_mul(step_stride(limits))?
        .checked_add(STEP_BYTES)?;
    let activations = plan.activation_len() as u64 * size_of::<f32>() as u64;
    let weights = size_of_val(plan.weights()) as u64;
    let storage_limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
    if u64::from(controls) > limits.max_buffer_size
        || weights.max(activations).max(RESULT_BYTES) > storage_limit
    {
        return None;
    }

    // Include a cold weight upload even when the active device is warm.
    Some(Budget {
        bytes: weights + activations + u64::from(controls) + RESULT_BYTES,
        draws,
        textures: 0,
    })
}

struct Network {
    weights: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    infer: wgpu::ComputePipeline,
    decode: wgpu::ComputePipeline,
}

impl Network {
    fn new(device: &wgpu::Device, plan: &FacePlan) -> Self {
        let weights = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("face-detection.weights"),
            contents: bytemuck::cast_slice(plan.weights()),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let storage = |read_only, size| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(LABEL),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(u64::from(STEP_BYTES)),
                    },
                ),
                entry(2, storage(true, 16)),
                entry(3, storage(false, 16)),
                entry(4, storage(false, RESULT_BYTES)),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                    include_str!("face_detection_gpu.wgsl")
                )
                .into(),
            ),
        });
        let pipeline = |name| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            weights,
            layout,
            infer: pipeline("infer"),
            decode: pipeline("decode"),
        }
    }
}

#[derive(Default)]
pub(crate) struct FaceDetectionGpu {
    yunet_2023: OnceLock<Network>,
}

impl FaceDetectionGpu {
    /// The caller has admitted the plan and its full-frame source before
    /// recording any part of the enclosing histogram operation.
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        plan: &FacePlan,
        source: &wgpu::Texture,
    ) -> wgpu::Buffer {
        debug_assert!(budget(plan, &device.limits()).is_some());
        debug_assert_eq!(plan.extent().width(), source.width());
        debug_assert_eq!(plan.extent().height(), source.height());
        let network = match plan.profile().model() {
            FaceModel::YuNet2023 => self.yunet_2023.get_or_init(|| Network::new(device, plan)),
        };
        let stride = step_stride(&device.limits());
        let mut bytes = vec![0; stride as usize * (plan.steps().len() - 1) + STEP_BYTES as usize];
        for (dst, step) in bytes.chunks_mut(stride as usize).zip(plan.steps()) {
            dst[..STEP_BYTES as usize].copy_from_slice(bytemuck::bytes_of(step));
        }
        let steps = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("face-detection.steps"),
            contents: &bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let activations = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("face-detection.activations"),
            size: plan.activation_len() as u64 * size_of::<f32>() as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let regions = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("face-detection.regions"),
            size: RESULT_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let view = source.create_view(&Default::default());
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &network.layout,
            entries: &[
                entry(0, wgpu::BindingResource::TextureView(&view)),
                entry(
                    1,
                    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &steps,
                        offset: 0,
                        size: wgpu::BufferSize::new(u64::from(STEP_BYTES)),
                    }),
                ),
                entry(2, network.weights.as_entire_binding()),
                entry(3, activations.as_entire_binding()),
                entry(4, regions.as_entire_binding()),
            ],
        });
        for (index, step) in plan.steps().iter().enumerate() {
            let [x, y] = grid(step);
            let kernel = if step[0] == DECODE {
                &network.decode
            } else {
                &network.infer
            };
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(kernel);
            pass.set_bind_group(0, &group, &[index as u32 * stride]);
            pass.dispatch_workgroups(x, y, 1);
        }
        regions
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use mondrian_core::WorkingColorSpace;
    use mondrian_effects::{face_detection::FaceProfile, EffectFrameExtent};

    fn plan(width: u32, height: u32) -> FacePlan {
        FacePlan::new(
            FaceProfile::new(FaceModel::YuNet2023, WorkingColorSpace::LinearRec709),
            EffectFrameExtent::new(width, height),
        )
    }

    #[test]
    fn detector_charges_exact_buffers_and_rejects_limits_before_recording() {
        let limits = wgpu::Limits::default();
        let full = plan(4096, 2160);
        let b = budget(&full, &limits).unwrap();
        let arena = full.activation_len() as u64 * 4;
        let controls = (full.steps().len() - 1) as u64 * 256 + 48;
        assert_eq!(
            b.bytes,
            arena + size_of_val(full.weights()) as u64 + controls + 128
        );
        assert_eq!(b.draws as usize, full.steps().len());
        assert_eq!(b.textures, 0);
        assert_eq!(budget(&plan(2048, 1080), &limits).unwrap().bytes, b.bytes);
        assert!(budget(&plan(0, 2160), &limits).is_none());
        for limited in [
            wgpu::Limits {
                max_storage_buffer_binding_size: arena - 1,
                ..limits.clone()
            },
            wgpu::Limits { max_buffer_size: arena - 1, ..limits.clone() },
            wgpu::Limits {
                max_compute_workgroup_storage_size: WORKGROUP_BYTES - 1,
                ..limits.clone()
            },
            wgpu::Limits {
                max_dynamic_uniform_buffers_per_pipeline_layout: 0,
                ..limits.clone()
            },
            wgpu::Limits {
                max_compute_workgroups_per_dimension: 1,
                ..limits.clone()
            },
            wgpu::Limits {
                max_storage_buffers_per_shader_stage: 2,
                ..limits.clone()
            },
        ] {
            assert!(budget(&full, &limited).is_none());
        }
    }

    fn device_regions(
        context: &crate::GpuContext,
        detector: &FaceDetectionGpu,
        plan: &FacePlan,
        pixels: &[[f32; 4]],
    ) -> FaceRegions {
        let (device, queue) = (&context.device, &context.queue);
        let source = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: plan.extent().width(),
                    height: plan.extent().height(),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::default(),
            bytemuck::cast_slice(pixels),
        );
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: RESULT_BYTES,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        let regions = detector.record(device, &mut encoder, plan, &source);
        encoder.copy_buffer_to_buffer(&regions, 0, &readback, 0, Some(RESULT_BYTES));
        queue.submit(Some(encoder.finish()));
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |status| status.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mapped = slice.get_mapped_range().unwrap();
        bytemuck::pod_read_unaligned(&mapped)
    }

    pub(crate) fn portrait() -> Vec<[f32; 4]> {
        let photo = image::load_from_memory(include_bytes!("../tests/data/astronaut.png"))
            .unwrap()
            .to_rgb8();
        assert_eq!(photo.dimensions(), (512, 512));
        let linear = |value: u8| {
            let x = f32::from(value) / 255.;
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        photo
            .pixels()
            .map(|p| {
                let [r, g, b] = p.0.map(linear);
                [r, g, b, 1.]
            })
            .collect()
    }

    #[test]
    fn face_detection_matches_cpu_for_one_face_two_faces_and_hidden_rgb_on_physical_gpu() {
        let context =
            pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
                .unwrap();
        assert!(matches!(
            context.adapter.get_info().device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ));
        let detector = FaceDetectionGpu::default();
        let mut portrait = portrait();
        let compare = |width, pixels: &[[f32; 4]]| {
            let plan = plan(width, 512);
            let cpu = plan.detect(pixels).unwrap();
            let gpu = device_regions(&context, &detector, &plan, pixels);
            assert_eq!(gpu, cpu, "width {width}");
            gpu
        };
        let contains = |regions: FaceRegions, left: u32| {
            assert!(
                regions.iter().any(|&[x0, y0, x1, y1]| {
                    (left + 140..=left + 200).contains(&x0)
                        && (left + 250..=left + 305).contains(&x1)
                        && (35..=95).contains(&y0)
                        && (155..=205).contains(&y1)
                }),
                "missing portrait at {left} in {regions:?}"
            );
        };
        contains(compare(512, &portrait), 0);
        // Force a non-integral scale and bottom padding on the same device.
        let mut pair = vec![[0.; 4]; 1033 * 512];
        for (src, row) in portrait.chunks_exact(512).zip(pair.chunks_exact_mut(1033)) {
            row[..512].copy_from_slice(src);
            row[521..].copy_from_slice(src);
        }
        let two = compare(1033, &pair);
        contains(two, 0);
        contains(two, 521);
        for pixel in &mut portrait {
            pixel[3] = 0.;
        }
        assert_eq!(compare(512, &portrait), [[0; 4]; MAX_FACES]);
    }
}
