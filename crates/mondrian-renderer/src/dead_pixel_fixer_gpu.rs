use crate::{gpu_command::GpuCommandEncoder, spatial_pass_gpu::EffectSpatialGpuError};
use mondrian_effects::dead_pixel_fixer::DeadPixelGpuPacket;
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.dead-pixel-fixer";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

pub(crate) struct DeadPixelFixerGpu(wgpu::RenderPipeline);

impl DeadPixelFixerGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(include_str!("dead_pixel_fixer.wgsl").into()),
        });
        let mut entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(32),
                },
                count: None,
            },
        ];
        entries.extend([48, 8, 4].into_iter().enumerate().map(|(index, size)| {
            wgpu::BindGroupLayoutEntry {
                binding: index as u32 + 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(size),
                },
                count: None,
            }
        }));
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(LABEL),
            entries: &entries,
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        Self(
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(LABEL),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &[("tile_edge", f64::from(DeadPixelGpuPacket::TILE_EDGE))],
                        ..Default::default()
                    },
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
            }),
        )
    }

    pub(crate) fn packet_fits(packet: &DeadPixelGpuPacket, limits: &wgpu::Limits) -> bool {
        let max_binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        packet
            .storage_bytes()
            .into_iter()
            .zip([48, 8, 4])
            .all(|(length, minimum)| length.max(minimum) <= max_binding)
            && limits.max_uniform_buffer_binding_size >= 32
            && limits.max_storage_buffers_per_shader_stage >= 3
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        packet: &DeadPixelGpuPacket,
    ) -> Result<(), EffectSpatialGpuError> {
        if source.format() != FORMAT
            || destination.format() != FORMAT
            || source.size() != destination.size()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "dead_pixel_fixer_texture_format",
            ));
        }
        if !Self::packet_fits(packet, &device.limits()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "dead_pixel_fixer_device_budget",
            ));
        }
        let upload = |bytes: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents: bytes,
                usage,
            })
        };
        let settings = upload(
            bytemuck::cast_slice(&packet.settings),
            wgpu::BufferUsages::UNIFORM,
        );
        let mut storage = Vec::with_capacity(3);
        for (bytes, minimum) in [
            (bytemuck::cast_slice(packet.patches.as_slice()), 48),
            (bytemuck::cast_slice(packet.ranges.as_slice()), 8),
            (bytemuck::cast_slice(packet.indices.as_slice()), 4),
        ] {
            let dummy = [0; 48];
            let contents = if bytes.is_empty() {
                &dummy[..minimum]
            } else {
                bytes
            };
            storage.push(upload(contents, wgpu::BufferUsages::STORAGE));
        }
        let source = source.create_view(&Default::default());
        let destination = destination.create_view(&Default::default());
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&source),
            },
            wgpu::BindGroupEntry { binding: 1, resource: settings.as_entire_binding() },
        ];
        entries.extend(
            storage.iter().enumerate().map(|(index, buffer)| wgpu::BindGroupEntry {
                binding: index as u32 + 2,
                resource: buffer.as_entire_binding(),
            }),
        );
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.0.get_bind_group_layout(0),
            entries: &entries,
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
        pass.set_pipeline(&self.0);
        pass.set_bind_group(0, &bindings, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}
