//! The contour compute pass writes the tail of the ordinary particle record
//! buffer directly. There is no CPU readback or private texture copy.
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::particle_system::wave_image::{EDGES, GRID, WORK_BYTES};
use wgpu::util::DeviceExt;

pub(super) type Controls = [[f32; 4]; 6];

pub(super) struct ImageTrace {
    stages: [wgpu::ComputePipeline; 4],
    bindings: wgpu::BindGroupLayout,
}

impl ImageTrace {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let buffer = |slot, ty| {
            entry(
                slot,
                wgpu::BindingType::Buffer {
                    ty,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            )
        };
        let label = Some("mondrian.particle-system.contour");
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label,
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                buffer(1, wgpu::BufferBindingType::Uniform),
                buffer(2, wgpu::BufferBindingType::Storage { read_only: false }),
                buffer(3, wgpu::BufferBindingType::Storage { read_only: false }),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label,
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let code = format!(
            "const EDGE_COUNT: u32 = {EDGES}u;\n{}\n{}\n{}",
            include_str!("../float_pair.wgsl"),
            include_str!("../picture_sampling.wgsl"),
            include_str!("image.wgsl")
        );
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label,
            source: wgpu::ShaderSource::Wgsl(code.into()),
        });
        let stages = ["classify", "horizontal", "vertical", "trace"].map(|name| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        Self { stages, bindings }
    }

    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        picture: &wgpu::TextureView,
        records: &wgpu::Buffer,
        controls: &Controls,
    ) {
        let label = Some("mondrian.particle-system.contour");
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label,
            contents: bytemuck::bytes_of(controls),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let scratch = device.create_buffer(&wgpu::BufferDescriptor {
            label,
            size: WORK_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label,
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(picture),
                },
                wgpu::BindGroupEntry { binding: 1, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: scratch.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: records.as_entire_binding() },
            ],
        });
        for (i, stage) in self.stages.iter().enumerate() {
            let mut pass = encoder
                .begin_compute_pass(&wgpu::ComputePassDescriptor { label, timestamp_writes: None });
            pass.set_pipeline(stage);
            pass.set_bind_group(0, &group, &[]);
            let n = if i == 3 { 1 } else { GRID.div_ceil(8) as u32 };
            pass.dispatch_workgroups(n, n, 1);
        }
    }
}
