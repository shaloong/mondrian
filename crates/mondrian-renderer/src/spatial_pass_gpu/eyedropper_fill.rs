//! One bounded window reduction and one direct write to the spatial output.
//! The CPU and GPU resolve the exact same integer window before execution.

use super::EffectSpatialGpuError;
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{AverageMode, EyedropperFillGrade};
use std::sync::OnceLock;
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.effect-spatial.eyedropper-fill";
const GROUP: u32 = 256;
type Controls = [[u32; 4]; 3];
const CONTROL_BYTES: u64 = size_of::<Controls>() as u64;

pub(crate) struct EyedropperPlan {
    controls: Controls,
    mode: AverageMode,
    samples: u32,
    merges: u32,
    pixels: u64,
}

impl EyedropperPlan {
    pub(crate) fn new(
        grade: EyedropperFillGrade,
        width: u32,
        height: u32,
        limits: &wgpu::Limits,
    ) -> Result<Self, EffectSpatialGpuError> {
        let rect = grade.sample_window(width, height).ok_or(EffectSpatialGpuError::EmptyFrame)?;
        let samples = rect[2] * rect[3];
        let mode = grade.mode();
        let merges = if mode == AverageMode::Mode {
            samples.div_ceil(GROUP).next_power_of_two().ilog2()
        } else {
            0
        };
        let [r, g, b] = grade.luminance_coefficients();
        let blend = if grade.is_identity() {
            1.
        } else {
            grade.blend_with_original()
        };
        let controls = [
            rect,
            [r, g, b, blend].map(f32::to_bits),
            [
                mode.as_u32(),
                u32::from(grade.preserve_alpha()),
                (merges % 2) * samples,
                0,
            ],
        ];
        let plan = Self {
            controls,
            mode,
            samples,
            merges,
            pixels: u64::from(width) * u64::from(height),
        };
        if limits.max_compute_invocations_per_workgroup < GROUP
            || limits.max_compute_workgroup_size_x < GROUP
            || limits.max_compute_workgroup_size_y < 16
            || limits.max_compute_workgroup_storage_size < 8192
            || limits.max_storage_buffers_per_shader_stage == 0
            || limits.max_storage_textures_per_shader_stage == 0
            || limits.max_compute_workgroups_per_dimension
                < width.max(height).div_ceil(16).max(samples.div_ceil(GROUP))
            || limits.max_buffer_size < plan.storage_bytes().max(CONTROL_BYTES)
            || limits.max_storage_buffer_binding_size < plan.storage_bytes()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "eyedropper_fill_device_limits",
            ));
        }
        Ok(plan)
    }

    fn storage_bytes(&self) -> u64 {
        // The runtime-sized storage member needs at least one item. Merge
        // banks are allocated only when more than one block is required.
        let entries = if self.mode == AverageMode::Mode {
            u64::from(self.samples) * (1 + u64::from(self.merges > 0))
        } else {
            1
        };
        (16 + entries * 8).next_multiple_of(16)
    }

    pub(crate) fn scratch_bytes(&self) -> u64 {
        self.storage_bytes() + (1 + u64::from(self.merges)) * CONTROL_BYTES
    }

    pub(crate) fn draws(&self) -> u32 {
        2 + u32::from(self.mode == AverageMode::Mode) + self.merges
    }

    pub(crate) fn draw_pixels(&self) -> u64 {
        self.pixels + u64::from(self.samples) * u64::from(self.draws() - 1)
    }
}

// Lazily compile just the kernels needed for the selected statistic.
pub(super) struct EyedropperGpu {
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
    mean: OnceLock<wgpu::ComputePipeline>,
    median: OnceLock<wgpu::ComputePipeline>,
    sort: OnceLock<wgpu::ComputePipeline>,
    merge: OnceLock<wgpu::ComputePipeline>,
    mode: OnceLock<wgpu::ComputePipeline>,
    fill: OnceLock<wgpu::ComputePipeline>,
}

impl EyedropperGpu {
    pub(super) fn new(device: &wgpu::Device) -> Self {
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
                entry(2, buffer(wgpu::BufferBindingType::Uniform, CONTROL_BYTES)),
                entry(
                    3,
                    buffer(wgpu::BufferBindingType::Storage { read_only: false }, 32),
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
            source: wgpu::ShaderSource::Wgsl(include_str!("eyedropper_fill.wgsl").into()),
        });
        Self {
            layout,
            pipeline_layout,
            module,
            mean: OnceLock::new(),
            median: OnceLock::new(),
            sort: OnceLock::new(),
            merge: OnceLock::new(),
            mode: OnceLock::new(),
            fill: OnceLock::new(),
        }
    }

    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        plan: EyedropperPlan,
    ) {
        let storage = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: plan.storage_bytes(),
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let input = source.create_view(&Default::default());
        let output = destination.create_view(&Default::default());
        let bind = |controls: &Controls| {
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents: bytemuck::bytes_of(controls),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(LABEL),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&input),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&output),
                    },
                    wgpu::BindGroupEntry { binding: 2, resource: buffer.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: storage.as_entire_binding() },
                ],
            })
        };
        let group = bind(&plan.controls);
        let mut dispatch = |kernel: &OnceLock<wgpu::ComputePipeline>,
                            entry: &'static str,
                            group: &wgpu::BindGroup,
                            x,
                            y| {
            let pipeline = kernel.get_or_init(|| {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(entry),
                    layout: Some(&self.pipeline_layout),
                    module: &self.module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    cache: None,
                })
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(entry),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(x, y, 1);
        };
        match plan.mode {
            AverageMode::Mean | AverageMode::Luminance => {
                dispatch(&self.mean, "mean", &group, 1, 1)
            }
            AverageMode::Median => dispatch(&self.median, "median", &group, 1, 1),
            AverageMode::Mode => {
                let groups = plan.samples.div_ceil(GROUP);
                dispatch(&self.sort, "sort_blocks", &group, groups, 1);
                for step in 0..plan.merges {
                    let mut controls = plan.controls;
                    controls[2][2] = (step % 2) * plan.samples;
                    controls[2][3] = GROUP << step;
                    dispatch(&self.merge, "merge_runs", &bind(&controls), groups, 1);
                }
                dispatch(&self.mode, "mode", &group, 1, 1);
            }
        }
        dispatch(
            &self.fill,
            "fill",
            &group,
            source.width().div_ceil(16),
            source.height().div_ceil(16),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eyedropper_fill_bounds_each_merge_and_refuses_insufficient_storage() {
        let mut limits = wgpu::Limits::default();
        for (radius, n, merges) in [(0.5, 1, 0), (7., 225, 0), (8., 289, 1), (200., 160801, 10)] {
            let grade =
                EyedropperFillGrade::new([200., 200.], radius, AverageMode::Mode, false, 0.)
                    .unwrap();
            let plan = EyedropperPlan::new(grade, 4096, 2160, &limits).unwrap();
            assert_eq!(plan.draws(), 3 + merges);
            assert_eq!(plan.draw_pixels(), 4096 * 2160 + n * u64::from(2 + merges));
            let banks = if merges > 0 { 2 } else { 1 };
            let storage = (16 + 8 * n * banks).next_multiple_of(16);
            assert_eq!(plan.scratch_bytes(), storage + 48 * u64::from(1 + merges));
            limits.max_storage_buffer_binding_size = storage - 1;
            assert!(EyedropperPlan::new(grade, 4096, 2160, &limits).is_err());
            limits.max_storage_buffer_binding_size = storage;
            assert!(EyedropperPlan::new(grade, 4096, 2160, &limits).is_ok());
            limits = wgpu::Limits::default();
        }
    }
}
