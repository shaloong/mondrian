//! GPU-resident bidirectional motion analysis. One workspace may serve a
//! sequence of pairs in command order. Final fields own their independent
//! buffers, so the next analysis cannot overwrite a consumer's input.
#[cfg(test)]
mod tests;

use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::dense_flow::{FlowLevel, FlowPlan, FlowSearch};
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.bidirectional-flow";
const COUNTERS: u64 = 144;
const MAX_CANDIDATES: u64 = 33 * 33 + 25;
const STATS_BYTES: u64 = (COUNTERS + 2 + 2 * MAX_CANDIDATES) * 4;
const HEADER: u64 = 32;
// MotionField includes one runtime array element rounded up to struct alignment.
pub(crate) const MIN_FIELD_BYTES: u64 = HEADER + 16;
const LANES: u32 = 256;
type Controls = [[u32; 4]; 6];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Budget {
    /// Reusable across sequential pairs with the same plan and luma weights.
    pub(crate) scratch_bytes: u64,
    /// Per-pair projected grid and scene/validity header.
    pub(crate) field_bytes: u64,
    pub(crate) dispatches: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct DevicePlan {
    smoothing: mondrian_effects::dense_flow::FlowSmoothing,
    levels: Vec<FlowLevel>,
    guides: u64,
    coarse: u64,
    pub(crate) budget: Budget,
}

impl DevicePlan {
    pub(crate) fn new(plan: &FlowPlan, limits: &wgpu::Limits) -> Option<Self> {
        let levels: Vec<_> = plan.levels().collect();
        let [w, h] = levels[0].extent;
        let max_groups = limits.max_compute_workgroups_per_dimension;
        let consensus_diameter = 2 * levels[0].consensus_radius + 1;
        if w.max(h) > limits.max_texture_dimension_2d
            || max_groups < (w.max(h) + 6).div_ceil(8)
            || max_groups < consensus_diameter * consensus_diameter + 25
            || limits.max_compute_invocations_per_workgroup < LANES
            || limits.max_compute_workgroup_size_x < LANES
            || limits.max_compute_workgroup_size_y < 16
            || limits.max_compute_workgroup_storage_size < 3072
            || limits.max_storage_buffers_per_shader_stage < 4
            || limits.max_sampled_textures_per_shader_stage < 2
            || limits.max_uniform_buffers_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || limits.max_bindings_per_bind_group < 7
            || limits.max_bind_groups < 1
        {
            return None;
        }
        let guides = levels
            .iter()
            .map(|level| u64::from((level.extent[0] + 6) * (level.extent[1] + 6)) * 8)
            .sum::<u64>();
        let coarse = levels[1..]
            .iter()
            .filter(|level| level.search.produces_grid())
            .map(|level| u64::from(level.grid[0] * level.grid[1]) * 16)
            .sum::<u64>()
            .max(8);
        let field_bytes = (plan.retained_bytes() + HEADER).max(MIN_FIELD_BYTES);
        // Keep histogram comparisons and counters within the same u32
        // arithmetic as the device. Abort admission before any allocation.
        if u64::from(w) * u64::from(h) * 20 > u64::from(u32::MAX)
            || [guides, coarse, field_bytes, STATS_BYTES].into_iter().any(|size| {
                size > limits.max_buffer_size || size > limits.max_storage_buffer_binding_size
            })
        {
            return None;
        }
        let budget = Budget {
            scratch_bytes: guides
                + coarse
                + STATS_BYTES
                + levels.len() as u64 * size_of::<Controls>() as u64,
            field_bytes,
            dispatches: 2
                + 3 * levels.len() as u32
                + 2 * plan.smoothing().iterations()
                + levels.iter().filter(|level| level.search.produces_grid()).count() as u32,
        };
        Some(Self {
            smoothing: plan.smoothing(),
            levels,
            guides,
            coarse,
            budget,
        })
    }

    pub(crate) fn workspace(&self, device: &wgpu::Device, luma: [f32; 3]) -> Option<Workspace> {
        if luma.iter().any(|v| !v.is_finite() || v.abs() > 2.)
            || (luma.iter().sum::<f32>() - 1.).abs() > 0.001
        {
            return None;
        }
        let mut guides = 0;
        let mut coarse = 0;
        let mut previous = [0; 2];
        let mut uniforms = Vec::with_capacity(self.levels.len());
        for (i, level) in self.levels.iter().enumerate() {
            let parent = self.levels.get(i + 1);
            let [w, h] = level.extent;
            let [cols, rows] = level.grid;
            let area = (w + 6) * (h + 6);
            let next = coarse
                + if i == 0 || !level.search.produces_grid() {
                    0
                } else {
                    2 * cols * rows
                };
            let [inner, outer] = level.support.radii();
            let probes =
                inner | (outer << 10) | (u32::from(level.support.compensates_brightness()) << 20);
            let controls: Controls = [
                [w, h, guides, area],
                [cols, rows, level.step, coarse],
                [previous[0], previous[1], next, level.consensus_radius],
                parent.map_or([0; 4], |p| [p.grid[0], p.grid[1], p.step, 1]),
                [
                    u32::from(i == 0),
                    match level.search {
                        FlowSearch::TranslationRefinement => 1,
                        FlowSearch::Block | FlowSearch::ConsensusOnly => 0,
                    },
                    self.smoothing.strengths()[0],
                    self.smoothing.strengths()[1],
                ],
                [
                    luma[0].to_bits(),
                    luma[1].to_bits(),
                    luma[2].to_bits(),
                    probes,
                ],
            ];
            uniforms.push(
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(LABEL),
                    contents: bytemuck::bytes_of(&controls),
                    usage: wgpu::BufferUsages::UNIFORM,
                }),
            );
            previous = [guides, w + 6];
            guides += 2 * area;
            coarse = next;
        }
        Some(Workspace {
            plan: self.clone(),
            uniforms,
            guides: storage(device, self.guides),
            coarse: storage(device, self.coarse),
            stats: storage(device, STATS_BYTES),
        })
    }
}

fn storage(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(LABEL),
        size,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    })
}

pub(crate) struct Workspace {
    plan: DevicePlan,
    uniforms: Vec<wgpu::Buffer>,
    guides: wgpu::Buffer,
    coarse: wgpu::Buffer,
    stats: wgpu::Buffer,
}

pub(crate) struct Field {
    pub(crate) buffer: wgpu::Buffer,
}

#[derive(Default)]
pub(crate) struct DenseFlowGpu(OnceLock<Kernels>);

struct Kernels {
    layout: wgpu::BindGroupLayout,
    clear: wgpu::ComputePipeline,
    build: wgpu::ComputePipeline,
    consensus: wgpu::ComputePipeline,
    select: wgpu::ComputePipeline,
    solve: wgpu::ComputePipeline,
    classify: wgpu::ComputePipeline,
    smooth: [wgpu::ComputePipeline; 2],
}

impl Kernels {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let image = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let buffer = |ty, size| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        };
        let storage = |size| buffer(wgpu::BufferBindingType::Storage { read_only: false }, size);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(LABEL),
            entries: &[
                entry(0, image),
                entry(1, image),
                entry(
                    2,
                    buffer(
                        wgpu::BufferBindingType::Uniform,
                        size_of::<Controls>() as u64,
                    ),
                ),
                entry(3, storage(4)),
                entry(4, storage(8)),
                entry(5, storage(STATS_BYTES)),
                entry(6, storage(MIN_FIELD_BYTES)),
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
                    include_str!("dense_flow_gpu/shared.wgsl"),
                    include_str!("dense_flow_gpu/pyramid.wgsl"),
                    include_str!("dense_flow_gpu/search.wgsl"),
                    include_str!("dense_flow_gpu/smoothing.wgsl"),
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
            clear: pipeline("flow_reset"),
            build: pipeline("flow_build"),
            consensus: pipeline("flow_consensus"),
            select: pipeline("flow_choose"),
            solve: pipeline("flow_solve"),
            classify: pipeline("flow_classify"),
            smooth: [pipeline("flow_even"), pipeline("flow_odd")],
        }
    }
}

impl DenseFlowGpu {
    /// Both images must be finite straight-coverage working frames at the
    /// planned extent. Nonfinite input sets the device-side invalid bit.
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        workspace: &mut Workspace,
        frames: [&wgpu::Texture; 2],
        recycled: Option<Field>,
        stopped: impl Fn() -> bool,
    ) -> Option<Field> {
        let plan = &workspace.plan;
        if frames.iter().any(|image| {
            [image.width(), image.height()] != plan.levels[0].extent
                || image.dimension() != wgpu::TextureDimension::D2
                || image.depth_or_array_layers() != 1
                || image.mip_level_count() != 1
                || image.sample_count() != 1
                || image.format() != wgpu::TextureFormat::Rgba32Float
                || !image.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        }) {
            return None;
        }
        let kernels = self.0.get_or_init(|| Kernels::new(device));
        let views = frames.map(|frame| frame.create_view(&Default::default()));
        // A serial consumer can hand back its field only after recording
        // every read. Retained pairs pass None and own independent buffers.
        let buffer = match recycled {
            Some(field) if field.buffer.size() == plan.budget.field_bytes => field.buffer,
            Some(_) => return None,
            None => storage(device, plan.budget.field_bytes),
        };
        let groups = workspace
            .uniforms
            .iter()
            .map(|controls| {
                let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(LABEL),
                    layout: &kernels.layout,
                    entries: &[
                        entry(0, wgpu::BindingResource::TextureView(&views[0])),
                        entry(1, wgpu::BindingResource::TextureView(&views[1])),
                        entry(2, controls.as_entire_binding()),
                        entry(3, workspace.guides.as_entire_binding()),
                        entry(4, workspace.coarse.as_entire_binding()),
                        entry(5, workspace.stats.as_entire_binding()),
                        entry(6, buffer.as_entire_binding()),
                    ],
                })
            })
            .collect::<Vec<_>>();
        let mut dispatch = |i: usize, kernel: &wgpu::ComputePipeline, x, y, z| {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(kernel);
            pass.set_bind_group(0, &groups[i], &[]);
            pass.dispatch_workgroups(x, y, z);
        };
        dispatch(0, &kernels.clear, 1, 1, 1);
        for (i, level) in plan.levels.iter().enumerate() {
            dispatch(
                i,
                &kernels.build,
                (level.extent[0] + 6).div_ceil(16),
                (level.extent[1] + 6).div_ceil(16),
                2,
            );
        }
        for (i, level) in plan.levels.iter().enumerate().rev() {
            let side = 2 * level.consensus_radius + 1;
            dispatch(i, &kernels.consensus, side * side + 25, 1, 2);
            dispatch(i, &kernels.select, 1, 1, 2);
            if !level.search.produces_grid() {
                continue;
            }
            dispatch(
                i,
                &kernels.solve,
                level.grid[0].div_ceil(8),
                level.grid[1].div_ceil(8),
                2,
            );
        }
        dispatch(0, &kernels.classify, 1, 1, 1);
        let [cols, rows] = plan.levels[0].grid;
        for _ in 0..plan.smoothing.iterations() {
            if stopped() {
                return None;
            }
            for kernel in &kernels.smooth {
                dispatch(0, kernel, cols.div_ceil(16), rows.div_ceil(8), 2);
            }
        }
        Some(Field { buffer })
    }
}
