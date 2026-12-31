//! Dedicated Float32 film damage pass with optional separable softening.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::film_damage::film_damage_gpu_controls;
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, EffectRasterStage};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.film-damage";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
pub(crate) const FILM_DAMAGE_CONTROL_BYTES: u64 =
    std::mem::size_of::<mondrian_effects::film_damage::FilmDamageControls>() as u64;

pub(crate) struct FilmDamageGpu {
    bindings: wgpu::BindGroupLayout,
    horizontal: wgpu::RenderPipeline,
    finish: wgpu::RenderPipeline,
}

impl FilmDamageGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(include_str!("film_damage.wgsl").into()),
        });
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
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(LABEL),
            entries: &[
                texture(0),
                texture(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(FILM_DAMAGE_CONTROL_BYTES),
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = |entry_point| {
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
                    entry_point: Some(entry_point),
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
            })
        };
        let horizontal = pipeline("fs_horizontal");
        let finish = pipeline("fs_finish");
        Self { bindings, horizontal, finish }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        raster_stage: EffectRasterStage,
    ) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::FilmDamage { grade, sampling } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let stage = EffectFrameExtent::new(source.width(), source.height());
        let (primary_extent, bounds) = raster_stage
            .bind(stage)
            .map_err(|_| EffectSpatialGpuError::UnsupportedPass("film_damage_stage_bounds"))?;
        if source.format() != FORMAT
            || destination.format() != FORMAT
            || source.size() != destination.size()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "film_damage_texture_format",
            ));
        }
        let controls = film_damage_gpu_controls(**grade, primary_extent, bounds, sampling)?;
        let payload = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(&controls),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let intermediate = grade.has_blur().then(|| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mondrian.film-damage.associated-horizontal"),
                size: source.size(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        });
        if let Some(horizontal) = &intermediate {
            self.draw(
                device,
                encoder,
                &self.horizontal,
                [source, source, horizontal],
                &payload,
            );
        }
        self.draw(
            device,
            encoder,
            &self.finish,
            [source, intermediate.as_ref().unwrap_or(source), destination],
            &payload,
        );
        Ok(())
    }

    fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        [source, intermediate, destination]: [&wgpu::Texture; 3],
        payload: &wgpu::Buffer,
    ) {
        let source = source.create_view(&wgpu::TextureViewDescriptor::default());
        let intermediate = intermediate.create_view(&wgpu::TextureViewDescriptor::default());
        let destination = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&intermediate),
                },
                wgpu::BindGroupEntry { binding: 2, resource: payload.as_entire_binding() },
            ],
        });
        let mut render = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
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
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        render.set_pipeline(pipeline);
        render.set_bind_group(0, &bindings, &[]);
        render.draw(0..3, 0..1);
    }
}
