//! Ordered GPU Paint, using the same physical stamp and ordered tile tables as CPU.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::paint::PaintGpuPacket;
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.paint";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

pub(crate) struct PaintGpu {
    smudge_pickup: wgpu::ComputePipeline,
    composite: wgpu::RenderPipeline,
}

impl PaintGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(include_str!("paint.wgsl").into()),
        });
        let pickup_bindings = bindings(device, wgpu::ShaderStages::COMPUTE, &[2, 3, 6]);
        let pickup = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&pickup_bindings)],
            immediate_size: 0,
        });
        let draw_bindings = bindings(device, wgpu::ShaderStages::FRAGMENT, &[2, 3, 4, 5, 7]);
        let draw = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&draw_bindings)],
            immediate_size: 0,
        });
        let smudge_pickup = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(LABEL),
            layout: Some(&pickup),
            module: &shader,
            entry_point: Some("pick_up_smudge"),
            compilation_options: Default::default(),
            cache: None,
        });
        let composite = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(LABEL),
            layout: Some(&draw),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { smudge_pickup, composite }
    }

    pub(crate) fn packet_fits(packet: &PaintGpuPacket, limits: &wgpu::Limits) -> bool {
        let binding_limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        packet.storage_sizes().into_iter().all(|len| len <= binding_limit)
            && limits.max_uniform_buffer_binding_size >= 32
            && limits.max_storage_buffers_per_shader_stage >= 5
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        packet: &PaintGpuPacket,
    ) -> Result<(), EffectSpatialGpuError> {
        if source.format() != FORMAT
            || destination.format() != FORMAT
            || source.size() != destination.size()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "paint_texture_format",
            ));
        }
        if packet.is_empty() || !Self::packet_fits(packet, &device.limits()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "paint_device_budget",
            ));
        }
        let upload = |contents, usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents,
                usage,
            })
        };
        let storage = |data| upload(data, wgpu::BufferUsages::STORAGE);
        let settings = upload(
            bytemuck::cast_slice(&packet.settings),
            wgpu::BufferUsages::UNIFORM,
        );
        let strokes = storage(bytemuck::cast_slice(&packet.strokes));
        let dabs = storage(bytemuck::cast_slice(&packet.dabs));
        let ranges = storage(bytemuck::cast_slice(&packet.tile_ranges));
        let indices = storage(bytemuck::cast_slice(&packet.indices));
        let pigment = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: packet.storage_sizes()[4],
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let source = source.create_view(&Default::default());
        let destination = destination.create_view(&Default::default());
        let texture = wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&source),
        };
        if packet.needs_smudge() {
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(LABEL),
                layout: &self.smudge_pickup.get_bind_group_layout(0),
                entries: &[
                    texture.clone(),
                    bound(1, &settings),
                    bound(2, &strokes),
                    bound(3, &dabs),
                    bound(6, &pigment),
                ],
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("mondrian.paint.smudge-pickup"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.smudge_pickup);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((packet.strokes.len() as u32).div_ceil(32), 1, 1);
        }
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.composite.get_bind_group_layout(0),
            entries: &[
                texture,
                bound(1, &settings),
                bound(2, &strokes),
                bound(3, &dabs),
                bound(4, &ranges),
                bound(5, &indices),
                bound(7, &pigment),
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(LABEL),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &destination,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.composite);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

fn bound(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource: buffer.as_entire_binding() }
}

fn bindings(
    device: &wgpu::Device,
    visibility: wgpu::ShaderStages,
    storage: &[u32],
) -> wgpu::BindGroupLayout {
    let mut entries = vec![
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(32),
            },
            count: None,
        },
    ];
    entries.extend(storage.iter().map(|&binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: binding != 6 },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }));
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(LABEL),
        entries: &entries,
    })
}
