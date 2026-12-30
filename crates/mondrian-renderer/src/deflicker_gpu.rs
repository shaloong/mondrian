//! One frozen pair of working rasters and a fixed-size device reduction.
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::EffectFrameExtent;
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.temporal-deflicker";
pub(crate) type Controls = [[f32; 4]; 10];
const CONTROL_BYTES: u64 = size_of::<Controls>() as u64;
const MAP_BYTES: u64 = 6 * 16;
pub(crate) const SCRATCH_BYTES: u64 = CONTROL_BYTES + MAP_BYTES;

pub(crate) fn fits(extent: EffectFrameExtent, limits: &wgpu::Limits) -> bool {
    let edge = extent.width().max(extent.height());
    extent.width() > 0
        && extent.height() > 0
        && edge <= limits.max_texture_dimension_2d.min(1 << f32::MANTISSA_DIGITS)
        && limits.max_compute_invocations_per_workgroup >= 256
        && limits.max_compute_workgroup_size_x >= 128
        && limits.max_compute_workgroup_size_y >= 16
        && limits.max_compute_workgroups_per_dimension >= edge.div_ceil(16).max(3)
        && limits.max_compute_workgroup_storage_size >= 128 * 32
        && limits.max_storage_buffers_per_shader_stage > 0
        && limits.max_storage_textures_per_shader_stage > 0
        && limits.max_sampled_textures_per_shader_stage >= 2
        && limits.max_uniform_buffers_per_shader_stage > 0
        && limits.max_storage_buffer_binding_size >= MAP_BYTES
        && limits.max_uniform_buffer_binding_size >= CONTROL_BYTES
        && limits.max_buffer_size >= CONTROL_BYTES.max(MAP_BYTES)
}

pub(crate) struct DeflickerPipeline {
    layout: wgpu::BindGroupLayout,
    collect: wgpu::ComputePipeline,
    derive: wgpu::ComputePipeline,
    apply: wgpu::ComputePipeline,
}

impl DeflickerPipeline {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let buffer = |ty, size| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(LABEL),
            entries: &[
                entry(0, texture),
                entry(1, texture),
                entry(
                    2,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
                entry(3, buffer(wgpu::BufferBindingType::Uniform, CONTROL_BYTES)),
                entry(
                    4,
                    buffer(
                        wgpu::BufferBindingType::Storage { read_only: false },
                        MAP_BYTES,
                    ),
                ),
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
                    include_str!("float_pair.wgsl"),
                    include_str!("deflicker.wgsl"),
                )
                .into(),
            ),
        });
        let kernel = |name| {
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
            layout,
            collect: kernel("collect"),
            derive: kernel("derive"),
            apply: kernel("apply_map"),
        }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        sources: [&wgpu::Texture; 2],
        output: &wgpu::Texture,
        controls: &Controls,
    ) {
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::bytes_of(controls),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let storage = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: MAP_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let views = [sources[0], sources[1], output]
            .map(|texture| texture.create_view(&Default::default()));
        let texture = |binding: u32| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(&views[binding as usize]),
        };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.layout,
            entries: &[
                texture(0),
                texture(1),
                texture(2),
                wgpu::BindGroupEntry { binding: 3, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: storage.as_entire_binding() },
            ],
        });
        for (kernel, x, y) in [
            (&self.collect, 2, controls[6][3] as u32),
            (&self.derive, 1, 1),
            (
                &self.apply,
                output.width().div_ceil(16),
                output.height().div_ceil(16),
            ),
        ] {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(kernel);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(x, y, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deflicker_fixed_device_budget_covers_both_buffers_and_shared_reduction() {
        let extent = EffectFrameExtent::new(4096, 2160);
        let mut limits = wgpu::Limits::default();
        assert_eq!(SCRATCH_BYTES, 256);
        assert!(fits(extent, &limits));
        limits.max_storage_buffer_binding_size = MAP_BYTES - 1;
        assert!(!fits(extent, &limits));
        limits.max_storage_buffer_binding_size = MAP_BYTES;
        limits.max_compute_workgroup_storage_size = 4095;
        assert!(!fits(extent, &limits));
        limits.max_compute_workgroup_storage_size = 4096;
        assert!(fits(extent, &limits));
        limits.max_compute_workgroups_per_dimension = 255;
        assert!(!fits(extent, &limits));
    }
}
