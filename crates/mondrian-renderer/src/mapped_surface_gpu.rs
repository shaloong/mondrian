//! One-draw surface shaders sharing the same primary/map texture contract.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::lighting_effects::{lighting_effects_gpu_controls, LightingBumpGrid};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, EffectRasterBounds};
use wgpu::util::DeviceExt as _;

use std::sync::OnceLock;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
pub(crate) const LIGHTING_CONTROL_BYTES: u64 = 26 * 16;

pub(crate) struct SurfaceInputs<'a> {
    pub(crate) source: &'a wgpu::Texture,
    pub(crate) destination: &'a wgpu::Texture,
    pub(crate) primary_extent: EffectFrameExtent,
    pub(crate) map: Option<(&'a wgpu::Texture, [f32; 6])>,
}

pub(crate) const SURFACE_MAP_CONTROL_BYTES: u64 = 10 * 16;

#[derive(Default)]
pub(crate) struct SurfacePipelines {
    lighting: OnceLock<Pipeline>,
    projection: OnceLock<Pipeline>,
}

struct Pipeline {
    bindings: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl Pipeline {
    fn new(device: &wgpu::Device, label: &str, shader: &'static str, control_bytes: u64) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(shader.into()),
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
            label: Some(label),
            entries: &[
                texture(0),
                texture(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(control_bytes),
                    },
                    count: None,
                },
            ],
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
}

impl SurfacePipelines {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        inputs: SurfaceInputs<'_>,
    ) -> Result<(), EffectSpatialGpuError> {
        let SurfaceInputs { source, destination, primary_extent, map } = inputs;
        let label = pass.name();
        let stage = EffectFrameExtent::new(source.width(), source.height());
        let bounds = EffectRasterBounds::centered_on(primary_extent, stage).ok_or(
            EffectSpatialGpuError::UnsupportedPass("surface_stage_bounds"),
        )?;
        let (sampling, auxiliary) = match pass {
            EffectGpuSpatialPass::LightingEffects { sampling, auxiliary, .. }
            | EffectGpuSpatialPass::SurfaceMap { sampling, auxiliary, .. } => {
                (*sampling, *auxiliary)
            }
            _ => return Err(EffectSpatialGpuError::UnsupportedPass(label)),
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let (texture, grid) = match (auxiliary, map) {
            (None, None) => (source, None),
            (Some(policy), Some((texture, transform)))
                if transform.iter().all(|v| v.is_finite()) =>
            {
                (texture, Some((transform, policy)))
            }
            (Some(_), None) => return Err(EffectSpatialGpuError::MissingAuxiliaryInput),
            _ => return Err(EffectSpatialGpuError::UnsupportedPass("surface_map_input")),
        };
        if [source, texture, destination]
            .into_iter()
            .any(|texture| texture.format() != FORMAT)
            || destination.width() != stage.width()
            || destination.height() != stage.height()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "surface_texture_format",
            ));
        }
        let (lighting, projection);
        let (pipeline, controls): (&Pipeline, &[u8]) = match pass {
            EffectGpuSpatialPass::LightingEffects { grade, .. } => {
                let bump = grid.map(|(transform, policy)| LightingBumpGrid { policy, transform });
                lighting =
                    lighting_effects_gpu_controls(**grade, primary_extent, bounds, sampling, bump);
                (
                    self.lighting.get_or_init(|| {
                        Pipeline::new(
                            device,
                            label,
                            include_str!("lighting_effects.wgsl"),
                            LIGHTING_CONTROL_BYTES,
                        )
                    }),
                    bytemuck::cast_slice(&lighting),
                )
            }
            EffectGpuSpatialPass::SurfaceMap { grade, .. } => {
                projection = grade.gpu_controls(bounds, sampling, grid);
                (
                    self.projection.get_or_init(|| {
                        Pipeline::new(
                            device,
                            label,
                            include_str!("surface_map.wgsl"),
                            SURFACE_MAP_CONTROL_BYTES,
                        )
                    }),
                    bytemuck::cast_slice(&projection),
                )
            }
            _ => return Err(EffectSpatialGpuError::UnsupportedPass(label)),
        };
        let payload = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: controls,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let source = source.create_view(&wgpu::TextureViewDescriptor::default());
        let map = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let destination = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &pipeline.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&map),
                },
                wgpu::BindGroupEntry { binding: 2, resource: payload.as_entire_binding() },
            ],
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
        render.set_pipeline(&pipeline.pipeline);
        render.set_bind_group(0, &bindings, &[]);
        render.draw(0..3, 0..1);
        Ok(())
    }
}
