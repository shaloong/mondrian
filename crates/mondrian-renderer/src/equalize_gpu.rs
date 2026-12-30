//! Per-invocation device tables. The pipelines are reusable, the counts are not.
use crate::{gpu_command::GpuCommandEncoder, spatial_pass_gpu::EffectSpatialGpuError};
use mondrian_effects::{EffectFrameExtent, EqualizeGrade, EqualizeMode};
use std::sync::OnceLock;
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.equalize";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const TABLE_BYTES: u64 = 3 * 256 * 2 * 4;
const CONTROL_BYTES: u64 = std::mem::size_of::<[u32; 4]>() as u64;
const TILE: u32 = 64;
const EDGE: u32 = 16;

pub(crate) struct EqualizePlan {
    controls: [u32; 4],
    width: u32,
    height: u32,
}

impl EqualizePlan {
    pub(crate) const SCRATCH_BYTES: u64 = TABLE_BYTES + CONTROL_BYTES;
    pub(crate) const DISPATCHES: u32 = 3;

    pub(crate) fn new(grade: EqualizeGrade, extent: EffectFrameExtent) -> Option<Self> {
        let width = extent.width();
        let height = extent.height();
        // One shared channel can receive all three votes from every pixel.
        let votes = if grade.mode() == EqualizeMode::POOLED_RGB {
            3
        } else {
            1
        };
        if extent.is_empty() || u64::from(width) * u64::from(height) > u64::from(u32::MAX) / votes {
            return None;
        }
        Some(Self { controls: grade.gpu_controls(), width, height })
    }

    fn grids(&self) -> [[u32; 2]; 3] {
        [
            [self.width.div_ceil(TILE), self.height.div_ceil(TILE)],
            [self.controls[2], 1],
            [self.width.div_ceil(EDGE), self.height.div_ceil(EDGE)],
        ]
    }

    pub(crate) fn draw_pixels(&self) -> u64 {
        2 * u64::from(self.width) * u64::from(self.height) + 256 * u64::from(self.controls[2])
    }

    fn fits(&self, limits: &wgpu::Limits) -> bool {
        limits.max_compute_invocations_per_workgroup >= 256
            && limits.max_compute_workgroup_size_x >= 256
            && limits.max_compute_workgroup_size_y >= EDGE
            && limits.max_compute_workgroup_storage_size >= 3 * 256 * 4
            && limits.max_storage_buffers_per_shader_stage >= 1
            && limits.max_storage_textures_per_shader_stage >= 1
            && limits.max_buffer_size.min(limits.max_storage_buffer_binding_size) >= TABLE_BYTES
            && self
                .grids()
                .into_iter()
                .flatten()
                .all(|n| n <= limits.max_compute_workgroups_per_dimension)
    }
}

struct Pipelines {
    layout: wgpu::BindGroupLayout,
    stages: [wgpu::ComputePipeline; 3],
}

impl Pipelines {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let buffer = |ty, bytes| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(bytes),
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
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
                entry(2, buffer(wgpu::BufferBindingType::Uniform, CONTROL_BYTES)),
                entry(
                    3,
                    buffer(
                        wgpu::BufferBindingType::Storage { read_only: false },
                        TABLE_BYTES,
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
            source: wgpu::ShaderSource::Wgsl(include_str!("equalize.wgsl").into()),
        });
        let stages = ["histogram", "equalize_cdf", "remap"].map(|name| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        Self { layout, stages }
    }
}

#[derive(Default)]
pub(crate) struct EqualizeGpu {
    kernels: OnceLock<Pipelines>,
}

impl EqualizeGpu {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: EqualizeGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> Result<(), EffectSpatialGpuError> {
        if source.size() != destination.size()
            || source.format() != FORMAT
            || destination.format() != FORMAT
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
            || source == destination
        {
            return Err(EffectSpatialGpuError::UnsupportedPass("equalize_raster"));
        }
        let plan = EqualizePlan::new(
            grade,
            EffectFrameExtent::new(source.width(), source.height()),
        )
        .filter(|p| p.fits(&device.limits()))
        .ok_or(EffectSpatialGpuError::UnsupportedPass(
            "equalize_device_budget",
        ))?;
        let pipelines = self.kernels.get_or_init(|| Pipelines::new(device));
        let controls = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("equalize-controls"),
            contents: bytemuck::bytes_of(&plan.controls),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        // Fresh storage is zero-initialized by the device. Never reuse an
        // accumulator across frames or simultaneous instances in one graph.
        let tables = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("equalize-tables"),
            size: TABLE_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let input = source.create_view(&Default::default());
        let output = destination.create_view(&Default::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &pipelines.layout,
            label: Some(LABEL),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&input),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&output),
                },
                wgpu::BindGroupEntry { binding: 2, resource: controls.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: tables.as_entire_binding() },
            ],
        });
        for (pipeline, [x, y]) in pipelines.stages.iter().zip(plan.grids()) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(x, y, 1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equalize_budget_covers_all_channels_and_rejects_counter_overflow() {
        for mode in EqualizeMode::ALL {
            let grade = EqualizeGrade::new(mode, 100.).unwrap();
            let plan = EqualizePlan::new(grade, EffectFrameExtent::new(4096, 2160)).unwrap();
            let channels = if mode == EqualizeMode::Rgb { 3 } else { 1 };
            assert_eq!(plan.grids(), [[64, 34], [channels, 1], [256, 135]]);
            assert_eq!(
                plan.draw_pixels(),
                2 * 4096 * 2160 + u64::from(channels) * 256
            );
            assert_eq!(EqualizePlan::SCRATCH_BYTES, 6160);
            assert!(plan.fits(&wgpu::Limits::default()));
            assert!(!plan.fits(&wgpu::Limits {
                max_compute_invocations_per_workgroup: 255,
                ..Default::default()
            }));
            assert!(!plan.fits(&wgpu::Limits {
                max_storage_buffer_binding_size: TABLE_BYTES - 1,
                ..Default::default()
            }));
            assert!(EqualizePlan::new(grade, EffectFrameExtent::new(0, 1)).is_none());
            assert!(EqualizePlan::new(grade, EffectFrameExtent::new(65_536, 65_536)).is_none());
            assert_eq!(
                EqualizePlan::new(grade, EffectFrameExtent::new(40_000, 40_000)).is_none(),
                mode == EqualizeMode::POOLED_RGB
            );
        }
    }
}
