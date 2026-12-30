//! Device-only pooled tone mapping. Disabled neutralization avoids the
//! weighted-log reduction and curve construction altogether.
use crate::{
    gpu_command::GpuCommandEncoder,
    histogram_gpu::{self, Budget, HistogramGpu, HistogramSettings, Window},
    spatial_pass_gpu::EffectSpatialGpuError,
};
use mondrian_effects::{AutoCorrectGrade, EffectFrameExtent};
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.auto-correct";
const CONTROL_BYTES: u64 = 16;
fn table_bytes(grade: &AutoCorrectGrade) -> u64 {
    if grade.neutral_midtones() > 0. {
        (3 + 3 * 257) * 4
    } else {
        4
    }
}

pub(crate) fn budget(
    grade: &AutoCorrectGrade,
    extent: EffectFrameExtent,
    len: usize,
    limits: &wgpu::Limits,
) -> Option<Budget> {
    if !histogram_gpu::fits(extent, len, limits)
        || limits.max_storage_buffers_per_shader_stage < 2
        || limits.max_storage_textures_per_shader_stage < 1
        || limits.max_compute_workgroups_per_dimension
            < extent.width().max(extent.height()).div_ceil(16)
    {
        return None;
    }
    Some(Budget {
        bytes: histogram_gpu::scratch_bytes(len) + CONTROL_BYTES + table_bytes(grade),
        textures: 0,
        draws: histogram_gpu::dispatches(len) + 1 + 2 * u32::from(grade.neutral_midtones() > 0.),
    })
}

#[derive(Default)]
pub(crate) struct AutoCorrectGpu(OnceLock<Pipelines>);
struct Pipelines {
    layout: wgpu::BindGroupLayout,
    anchors: wgpu::ComputePipeline,
    curves: wgpu::ComputePipeline,
    correct: wgpu::ComputePipeline,
}

impl Pipelines {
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
        let storage = wgpu::BufferBindingType::Storage { read_only: false };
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
                entry(3, buffer(storage, histogram_gpu::DATA_BYTES)),
                entry(4, buffer(storage, 4)),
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
                    include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                    include_str!("histogram.wgsl"),
                    include_str!("auto_correct.wgsl")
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
            layout,
            anchors: pipeline("anchors"),
            curves: pipeline("curves"),
            correct: pipeline("correct"),
        }
    }
}

impl AutoCorrectGpu {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        histogram: &HistogramGpu,
        window: Window<'_>,
        grade: AutoCorrectGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = EffectFrameExtent::new(window.output.width(), window.output.height());
        budget(&grade, extent, window.frames.len(), &device.limits()).ok_or(
            EffectSpatialGpuError::UnsupportedPass("auto_correct_limits"),
        )?;
        let kernels = self.0.get_or_init(|| Pipelines::new(device));
        let data = histogram.record(
            device,
            encoder,
            window.frames,
            window.current,
            HistogramSettings {
                trim_black: grade.trim_black(),
                trim_white: grade.trim_white(),
                scene_detection: grade.scene_detection(),
                luma: None,
            },
        );
        let controls = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::bytes_of(&[
                grade.neutral_midtones(),
                grade.blend_with_original() / 100.,
                0.,
                0.,
            ]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let table = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: table_bytes(&grade),
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let [src, dst] = [window.frames[window.current], window.output]
            .map(|image| image.create_view(&Default::default()));
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &kernels.layout,
            entries: &[
                entry(0, wgpu::BindingResource::TextureView(&src)),
                entry(1, wgpu::BindingResource::TextureView(&dst)),
                entry(2, controls.as_entire_binding()),
                entry(3, data.buffer.as_entire_binding()),
                entry(4, table.as_entire_binding()),
            ],
        });
        let mut dispatch = |kernel: &wgpu::ComputePipeline, x, y| {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(kernel);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(x, y, 1);
        };
        if grade.neutral_midtones() > 0. {
            dispatch(&kernels.anchors, 3, 1);
            dispatch(&kernels.curves, 3, 1);
        }
        dispatch(
            &kernels.correct,
            extent.width().div_ceil(16),
            extent.height().div_ceil(16),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auto_correct_reserves_only_active_tables_and_rejects_unsupported_windows() {
        let dci = EffectFrameExtent::new(4096, 2160);
        let plain = AutoCorrectGrade::default();
        let neutral = AutoCorrectGrade::new(0.5, 0.2, 7., 1., 0.5, 0.).unwrap();
        let limits = wgpu::Limits::default();
        for (grade, samples, bytes, draws) in [
            (plain, 1, 20820, 3),
            (neutral, 1, 23912, 5),
            (plain, 5, 21076, 8),
            (neutral, 5, 24168, 10),
        ] {
            let plan = budget(&grade, dci, samples, &limits).unwrap();
            assert_eq!((plan.textures, plan.bytes, plan.draws), (0, bytes, draws));
        }
        for n in [0, 6, usize::MAX] {
            assert!(budget(&plain, dci, n, &limits).is_none());
        }
        for constrained in [
            wgpu::Limits { max_buffer_size: 20735, ..limits.clone() },
            wgpu::Limits {
                max_storage_buffer_binding_size: 20735,
                ..limits.clone()
            },
            wgpu::Limits {
                max_compute_workgroups_per_dimension: 255,
                ..limits.clone()
            },
            wgpu::Limits {
                max_storage_buffers_per_shader_stage: 1,
                ..limits.clone()
            },
            wgpu::Limits {
                max_storage_textures_per_shader_stage: 0,
                ..limits.clone()
            },
        ] {
            assert!(budget(&plain, dci, 1, &constrained).is_none());
        }
        let oversized = EffectFrameExtent::new(32768, 32768);
        let larger = wgpu::Limits { max_texture_dimension_2d: 32768, ..limits };
        assert!(budget(&plain, oversized, 5, &larger).is_none());
    }
}
