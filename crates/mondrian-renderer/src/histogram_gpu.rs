//! Shared histogram acquisition and scene segmentation. An invocation owns
//! its counters through the final consumer. Only working images cross the
//! pipeline boundary, never host-side statistics.
use std::sync::OnceLock;

use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{EffectFrameExtent, AUTO_CORRECT_TEMPORAL_MAX_SAMPLES};
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.window-histogram";
const SAMPLES: usize = AUTO_CORRECT_TEMPORAL_MAX_SAMPLES;
const _: () = assert!(SAMPLES == 5);
// Must match FrameHistogram and HistogramData in histogram.wgsl.
pub(crate) const DATA_BYTES: u64 = 16 + SAMPLES as u64 * (4 * 256 * 4 + 3 * 16);
type Controls = [[u32; 4]; 4];

pub(crate) struct Window<'a> {
    pub(crate) frames: &'a [&'a wgpu::Texture],
    pub(crate) current: usize,
    pub(crate) output: &'a wgpu::Texture,
}

impl Window<'_> {
    pub(crate) fn valid(&self) -> bool {
        let raster = |t: &wgpu::Texture| {
            t.dimension() == wgpu::TextureDimension::D2
                && t.sample_count() == 1
                && t.depth_or_array_layers() == 1
        };
        let dst = self.output;
        self.frames.len() <= SAMPLES
            && self.current < self.frames.len()
            && raster(dst)
            && dst.mip_level_count() == 1
            && dst.format() == wgpu::TextureFormat::Rgba32Float
            && dst.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
            && self.frames.iter().all(|t| {
                *t != dst
                    && raster(t)
                    && t.format() == dst.format()
                    && t.size() == dst.size()
                    && t.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            })
    }
}

pub(crate) fn budget(
    pass: &mondrian_effects::EffectGpuSpatialPass,
    extent: EffectFrameExtent,
    len: usize,
    limits: &wgpu::Limits,
) -> Option<Budget> {
    match pass {
        mondrian_effects::EffectGpuSpatialPass::AutoCorrect { grade } => {
            crate::auto_correct_gpu::budget(grade, extent, len, limits)
        }
        mondrian_effects::EffectGpuSpatialPass::ShadowHighlight { grade } => {
            crate::shadow_highlight_gpu::budget(grade, extent, len, limits)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    pub(crate) bytes: u64,
    pub(crate) textures: u64,
    pub(crate) draws: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct HistogramSettings {
    pub(crate) trim_black: f32,
    pub(crate) trim_white: f32,
    pub(crate) scene_detection: f32,
    // Additional luma histogram and positive-luma eligibility if present.
    pub(crate) luma: Option<[f32; 3]>,
}

pub(crate) struct HistogramData {
    pub(crate) buffer: wgpu::Buffer,
}

pub(crate) fn dispatches(len: usize) -> u32 {
    len as u32 + 1 + u32::from(len > 1)
}

pub(crate) fn scratch_bytes(len: usize) -> u64 {
    DATA_BYTES + size_of::<Controls>() as u64 * len as u64
}

pub(crate) fn fits(extent: EffectFrameExtent, len: usize, limits: &wgpu::Limits) -> bool {
    let side = extent.width().max(extent.height());
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    (1..=SAMPLES).contains(&len)
        && pixels > 0
        && pixels <= u64::from(u32::MAX) / (len as u64)
        && pixels < (1 << 30)
        && side <= limits.max_texture_dimension_2d
        && limits.max_compute_invocations_per_workgroup >= 256
        && limits.max_compute_workgroup_size_x >= 256
        && limits.max_compute_workgroup_size_y >= 16
        && limits.max_compute_workgroups_per_dimension >= side.div_ceil(64).max(5)
        && limits.max_compute_workgroup_storage_size >= 8192
        && limits.max_sampled_textures_per_shader_stage >= 1
        && limits.max_storage_buffers_per_shader_stage >= 1
        && limits.max_uniform_buffers_per_shader_stage >= 1
        && size_of::<Controls>() as u64 <= limits.max_uniform_buffer_binding_size
        && DATA_BYTES <= limits.max_buffer_size
        && DATA_BYTES <= limits.max_storage_buffer_binding_size
}

impl HistogramSettings {
    fn controls(self, index: usize, len: usize, current: usize) -> Controls {
        let parts = |x: f64| [x.to_bits() as u32, (x.to_bits() >> 32) as u32];
        let [a, b] = parts(f64::from(self.trim_black) / 100.);
        let [c, d] = parts(f64::from(self.trim_white) / 100.);
        let [e, f] = parts(f64::from(self.scene_detection) * 765.);
        let [r, g, blue] = self.luma.unwrap_or_default().map(f32::to_bits);
        [
            [
                index as u32,
                len as u32,
                current as u32,
                u32::from(self.luma.is_some()),
            ],
            [a, b, c, d],
            [e, f, 0, 0],
            [r, g, blue, 0],
        ]
    }
}

#[derive(Default)]
pub(crate) struct HistogramGpu(OnceLock<Pipelines>);

struct Pipelines {
    layout: wgpu::BindGroupLayout,
    collect: wgpu::ComputePipeline,
    boundaries: wgpu::ComputePipeline,
    prepare: wgpu::ComputePipeline,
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
                    buffer(
                        wgpu::BufferBindingType::Uniform,
                        size_of::<Controls>() as u64,
                    ),
                ),
                entry(
                    2,
                    buffer(
                        wgpu::BufferBindingType::Storage { read_only: false },
                        DATA_BYTES,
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
                    include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                    include_str!("histogram.wgsl"),
                    include_str!("histogram/ordered_counts.wgsl"),
                    include_str!("histogram/collect.wgsl"),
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
            collect: pipeline("collect"),
            boundaries: pipeline("boundaries"),
            prepare: pipeline("prepare"),
        }
    }
}

impl HistogramGpu {
    /// The caller has already admitted the complete, descriptor-matched window.
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        frames: &[&wgpu::Texture],
        current: usize,
        settings: HistogramSettings,
    ) -> HistogramData {
        let kernels = self.0.get_or_init(|| Pipelines::new(device));
        let len = frames.len();
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: DATA_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        for (index, frame) in frames.iter().enumerate() {
            let view = frame.create_view(&Default::default());
            let controls = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents: bytemuck::bytes_of(&settings.controls(index, len, current)),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(LABEL),
                layout: &kernels.layout,
                entries: &[
                    entry(0, wgpu::BindingResource::TextureView(&view)),
                    entry(1, controls.as_entire_binding()),
                    entry(2, buffer.as_entire_binding()),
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
            dispatch(
                &kernels.collect,
                frame.width().div_ceil(64),
                frame.height().div_ceil(64),
            );
            if index + 1 == len {
                if len > 1 {
                    dispatch(&kernels.boundaries, len as u32 - 1, 1);
                }
                dispatch(
                    &kernels.prepare,
                    if settings.luma.is_some() {
                        len as u32
                    } else {
                        3
                    },
                    1,
                );
            }
        }
        HistogramData { buffer }
    }
}
