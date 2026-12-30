//! Scalar keyer storage is private to one invocation. No staging texture
//! is needed to apply coverage, even after a multi-level reduction.
use super::{compute::ImageCompute, EffectSpatialGpuError};
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{
    qualifier_keyer::{KeyerGpuControls, KeyerGpuStage},
    PreparedQualifierKeyer,
};
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.effect-spatial.qualifier-keyer";
const SHADER: &str = concat!(
    include_str!("../float_pair.wgsl"),
    include_str!("rounded_f32.wgsl"),
    include_str!("qualifier_keyer.wgsl")
);

pub(crate) fn fits(keyer: &PreparedQualifierKeyer, size: [u32; 2], limits: &wgpu::Limits) -> bool {
    let [width, height] = size;
    let pixels = u64::from(width) * u64::from(height);
    let edge = width.max(height);
    let planes = keyer.gpu_planes();
    let plane_bytes = keyer.gpu_plane_bytes(pixels)[0];
    let controls = size_of::<KeyerGpuControls>() as u64;
    pixels != 0
        && pixels <= u64::from(u32::MAX)
        && edge <= limits.max_texture_dimension_2d
        && limits.max_compute_invocations_per_workgroup >= 256
        && limits.max_compute_workgroup_size_x >= 16
        && limits.max_compute_workgroup_size_y >= 16
        && limits.max_compute_workgroups_per_dimension >= edge.div_ceil(16)
        && limits.max_sampled_textures_per_shader_stage >= 1
        && limits.max_storage_textures_per_shader_stage >= 1
        && controls <= limits.max_uniform_buffer_binding_size
        && plane_bytes.max(controls) <= limits.max_buffer_size
        && plane_bytes <= limits.max_storage_buffer_binding_size
        && limits.max_uniform_buffers_per_shader_stage > u32::from(planes != 0)
        && (planes == 0
            || (limits.max_storage_buffers_per_shader_stage >= 3
                && limits.max_compute_workgroup_size_x >= 64
                && limits.max_compute_workgroups_per_dimension >= edge))
}

#[derive(Default)]
pub(super) struct KeyerGpu {
    direct: OnceLock<ImageCompute<KeyerGpuControls>>,
    staged: OnceLock<Stages>,
}

impl KeyerGpu {
    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        keyer: &PreparedQualifierKeyer,
        apply_inverted: Option<bool>,
    ) -> Result<(), EffectSpatialGpuError> {
        let size = [source.width(), source.height()];
        if !fits(keyer, size, &device.limits()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "qualifier_keyer_limits",
            ));
        }
        let views = [source, destination].map(|t| t.create_view(&Default::default()));
        let controls = keyer.gpu_controls(apply_inverted);
        if keyer.gpu_planes() == 0 {
            let kernel =
                self.direct.get_or_init(|| ImageCompute::new(device, LABEL, SHADER, "direct"));
            let group = kernel.bind(device, &views[0], &views[1], &controls);
            kernel.dispatch(encoder, &group, size[0].div_ceil(16), size[1].div_ceil(16));
        } else {
            self.staged
                .get_or_init(|| Stages::new(device))
                .record(device, encoder, size, &views, keyer, &controls);
        }
        Ok(())
    }
}

struct Stages {
    layout: wgpu::BindGroupLayout,
    select: wgpu::ComputePipeline,
    axis: wgpu::ComputePipeline,
    morph: wgpu::ComputePipeline,
    tone: wgpu::ComputePipeline,
    finish: wgpu::ComputePipeline,
}

impl Stages {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let buffer = |ty, size| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        };
        let storage = |read_only| buffer(wgpu::BufferBindingType::Storage { read_only }, 4);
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
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
                entry(
                    2,
                    buffer(
                        wgpu::BufferBindingType::Uniform,
                        size_of::<KeyerGpuControls>() as u64,
                    ),
                ),
                entry(3, storage(true)),
                entry(4, storage(false)),
                entry(5, storage(false)),
                entry(6, buffer(wgpu::BufferBindingType::Uniform, 16)),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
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
            select: kernel("build_matte"),
            axis: kernel("box_axis"),
            morph: kernel("morph_level"),
            tone: kernel("tone_stage"),
            finish: kernel("finish"),
        }
    }

    fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        size: [u32; 2],
        views: &[wgpu::TextureView; 2],
        keyer: &PreparedQualifierKeyer,
        controls: &KeyerGpuControls,
    ) {
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        let planes = keyer.gpu_plane_bytes(pixels).map(|size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(LABEL),
                size,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        });
        let uniform = |contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents,
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let constants = uniform(bytemuck::bytes_of(controls));
        let tile = size.map(|edge| edge.div_ceil(16));
        // Read, write, accumulator. Selection initializes plane 0. Each
        // ordinary stage swaps read/write. A completed morphology instead
        // publishes the accumulator, retaining both other planes for reuse.
        let mut slots = [1usize, 0, 2];
        keyer.visit_gpu_stages(|stage| {
            let (kernel, grid, params) = match stage {
                KeyerGpuStage::Direct => unreachable!("direct jobs use ImageCompute"),
                KeyerGpuStage::Select => (&self.select, tile, [0; 4]),
                KeyerGpuStage::Tone => (&self.tone, tile, [0; 4]),
                KeyerGpuStage::Finish => (&self.finish, tile, [0; 4]),
                KeyerGpuStage::BoxAxis { radius, edge, vertical, ratio } => {
                    let [lines, length] = if vertical { size } else { [size[1], size[0]] };
                    let segment = if radius > 4 { 128 } else { 1 };
                    (
                        &self.axis,
                        [lines.div_ceil(64), length.div_ceil(segment)],
                        [
                            radius,
                            edge.to_bits(),
                            u32::from(vertical),
                            u32::from(ratio),
                        ],
                    )
                }
                KeyerGpuStage::Morph { base, start, end, grow } => {
                    (&self.morph, tile, [base, start, end, u32::from(grow)])
                }
            };
            let description = uniform(bytemuck::bytes_of(&params));
            let [input, output, accum] = slots.map(|index| planes[index].as_entire_binding());
            let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(LABEL),
                layout: &self.layout,
                entries: &[
                    entry(0, wgpu::BindingResource::TextureView(&views[0])),
                    entry(1, wgpu::BindingResource::TextureView(&views[1])),
                    entry(2, constants.as_entire_binding()),
                    entry(3, input),
                    entry(4, output),
                    entry(5, accum),
                    entry(6, description.as_entire_binding()),
                ],
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(kernel);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(grid[0], grid[1], 1);
            slots.swap(
                0,
                if matches!(stage, KeyerGpuStage::Morph { start: 0, .. }) {
                    2
                } else {
                    1
                },
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qualifier_keyer_preflights_largest_plane_and_all_active_bindings() {
        let keyer = PreparedQualifierKeyer::new(
            mondrian_effects::QualifierKeyerOptions {
                pre_filter: 1.,
                blur_radius: 2000.,
                denoise_radius: 4,
                morph_iterations: 4,
                morph_radius: 8.,
                post_filter: 1.,
                ..Default::default()
            },
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        assert_eq!(keyer.gpu_pass_count(), 25);
        assert_eq!(keyer.gpu_planes(), 3);
        let size = [4096, 2160];
        let plane_bytes = 4096 * 2160 * 4;
        let mut limits = wgpu::Limits::default();
        assert!(fits(&keyer, size, &limits));
        assert!(!fits(&keyer, [4096, 0], &limits));
        limits.max_storage_buffer_binding_size = plane_bytes - 1;
        assert!(!fits(&keyer, size, &limits));
        limits.max_storage_buffer_binding_size = plane_bytes;
        assert!(fits(&keyer, size, &limits));
        limits.max_storage_buffers_per_shader_stage = 2;
        assert!(!fits(&keyer, size, &limits));
    }
}
