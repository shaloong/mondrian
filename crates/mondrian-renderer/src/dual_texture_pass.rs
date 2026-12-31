//! Fullscreen passes with unfiltered floating-point textures and one uniform.
use crate::gpu_command::GpuCommandEncoder;
use wgpu::util::DeviceExt as _;

pub(crate) type DualTexturePass = TexturePass<2>;
pub(crate) const VERTEX_ENTRY: &str = "vs_main";

/// The shader binds N input textures followed by a single uniform buffer.
pub(crate) struct TexturePass<const N: usize> {
    label: &'static str,
    bindings: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl DualTexturePass {
    pub(crate) fn new(
        device: &wgpu::Device,
        label: &'static str,
        shader: &'static str,
        fragment: &str,
        format: wgpu::TextureFormat,
        control_bytes: u64,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(shader.into()),
        });
        Self::from_module(device, label, &shader, fragment, format, control_bytes)
    }

    pub(crate) fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        texture: &wgpu::Texture,
        destination: &wgpu::Texture,
        controls: &[u8],
    ) {
        let label = self.label;
        let payload = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: controls,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        self.draw_bound(device, encoder, [source, texture], destination, &payload);
    }
}

impl<const N: usize> TexturePass<N> {
    /// A multipass program can reuse one shader module across entry points.
    pub(crate) fn from_module(
        device: &wgpu::Device,
        label: &'static str,
        shader: &wgpu::ShaderModule,
        fragment: &str,
        format: wgpu::TextureFormat,
        control_bytes: u64,
    ) -> Self {
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let mut entries = Vec::with_capacity(N + 1);
        entries.extend((0..N as u32).map(texture));
        entries.push(wgpu::BindGroupLayoutEntry {
            binding: N as u32,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(control_bytes),
            },
            count: None,
        });
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &entries,
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some(VERTEX_ENTRY),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fragment),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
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
        Self { label, bindings, pipeline }
    }

    /// Record with a uniform that can be shared by every draw in this chain.
    pub(crate) fn draw_bound(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        textures: [&wgpu::Texture; N],
        destination: &wgpu::Texture,
        payload: &wgpu::Buffer,
    ) {
        let label = self.label;
        let inputs = textures.map(|texture| texture.create_view(&Default::default()));
        let mut entries = Vec::with_capacity(N + 1);
        entries.extend(
            inputs.iter().enumerate().map(|(i, view)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(view),
            }),
        );
        entries.push(wgpu::BindGroupEntry {
            binding: N as u32,
            resource: payload.as_entire_binding(),
        });
        let destination = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.bindings,
            entries: &entries,
        });
        let mut render = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &destination,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        render.set_pipeline(&self.pipeline);
        render.set_bind_group(0, &bindings, &[]);
        render.draw(0..3, 0..1);
    }
}

/// Memory for one single-channel mask at the current raster extent.
pub(crate) fn mask_bytes([width, height]: [u32; 2]) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(size_of::<f32>() as u64)
}

/// Unfiltered temporary plane shared by selection and refinement passes.
pub(crate) fn mask_texture(
    device: &wgpu::Device,
    [width, height]: [u32; 2],
    label: &'static str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}
