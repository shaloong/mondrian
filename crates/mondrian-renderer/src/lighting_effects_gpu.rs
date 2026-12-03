//! Float32 lighting pass with an optional independently sized height map.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::lighting_effects::{lighting_effects_gpu_controls, LightingBumpGrid};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, EffectRasterBounds};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.lighting-effects";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
pub(crate) const LIGHTING_CONTROL_BYTES: u64 = 26 * 16;

pub(crate) struct LightingInputs<'a> {
    pub(crate) source: &'a wgpu::Texture,
    pub(crate) destination: &'a wgpu::Texture,
    pub(crate) primary_extent: EffectFrameExtent,
    pub(crate) bump: Option<(&'a wgpu::Texture, [f32; 6])>,
}

pub(crate) struct LightingEffectsGpu {
    bindings: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl LightingEffectsGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(include_str!("lighting_effects.wgsl").into()),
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
                        min_binding_size: wgpu::BufferSize::new(LIGHTING_CONTROL_BYTES),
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
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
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
        Self { bindings, pipeline }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        inputs: LightingInputs<'_>,
    ) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::LightingEffects { grade, sampling, auxiliary, .. } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let LightingInputs { source, destination, primary_extent, bump } = inputs;
        let stage = EffectFrameExtent::new(source.width(), source.height());
        let bounds = EffectRasterBounds::centered_on(primary_extent, stage).ok_or(
            EffectSpatialGpuError::UnsupportedPass("lighting_effects_stage_bounds"),
        )?;
        let (height, bump_grid) = match (*auxiliary, bump) {
            (None, None) => (source, None),
            (Some(policy), Some((height, transform))) => {
                (height, Some(LightingBumpGrid { policy, transform }))
            }
            _ => {
                return Err(EffectSpatialGpuError::UnsupportedPass(
                    "lighting_effects_bump_input",
                ))
            }
        };
        if [source, height, destination]
            .into_iter()
            .any(|texture| texture.format() != FORMAT)
            || destination.width() != stage.width()
            || destination.height() != stage.height()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "lighting_effects_texture_format",
            ));
        }
        let controls =
            lighting_effects_gpu_controls(**grade, primary_extent, bounds, sampling, bump_grid);
        let payload = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(&controls),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let source = source.create_view(&wgpu::TextureViewDescriptor::default());
        let height = height.create_view(&wgpu::TextureViewDescriptor::default());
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
                    resource: wgpu::BindingResource::TextureView(&height),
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
        render.set_pipeline(&self.pipeline);
        render.set_bind_group(0, &bindings, &[]);
        render.draw(0..3, 0..1);
        Ok(())
    }
}
