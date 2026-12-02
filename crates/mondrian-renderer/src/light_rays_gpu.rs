//! GPU emission pyramid and scene-linear Light Rays compositing.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_core::ImageSampling;
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, LightRaysGrade};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.light-rays";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const CONTROL_WORDS: usize = 21;
const CONTROL_BYTES: u64 = CONTROL_WORDS as u64 * 16;

pub(crate) struct LightRaysGpuPlan {
    extent: EffectFrameExtent,
    mips: u32,
    payload: [[f32; 4]; CONTROL_WORDS],
    pub(crate) draw_pixels: u64,
    pub(crate) scratch_bytes: u64,
    pub(crate) working_bytes: u64,
}

impl LightRaysGpuPlan {
    pub(crate) fn from_pass(
        pass: &EffectGpuSpatialPass,
        extent: EffectFrameExtent,
    ) -> Result<Self, EffectSpatialGpuError> {
        let EffectGpuSpatialPass::LightRays { grade, sampling } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        Self::new(**grade, sampling, extent)
    }

    pub(crate) fn new(
        grade: LightRaysGrade,
        sampling: ImageSampling,
        extent: EffectFrameExtent,
    ) -> Result<Self, EffectSpatialGpuError> {
        if extent.is_empty() {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let size = [extent.width(), extent.height()];
        let mips = grade.mip_levels(extent);
        let source_pixels = u64::from(size[0]) * u64::from(size[1]);
        let mip_pixels = grade.emission_pixels(extent);
        let scratch_bytes = mip_pixels.saturating_mul(16).saturating_add(CONTROL_BYTES);
        let payload = grade.gpu_controls(extent, sampling);
        Ok(Self {
            extent,
            mips,
            payload,
            draw_pixels: source_pixels.saturating_add(mip_pixels),
            scratch_bytes,
            working_bytes: source_pixels.saturating_mul(32).saturating_add(scratch_bytes),
        })
    }

    pub(crate) fn draws(&self) -> u32 {
        self.mips + 1
    }

    pub(crate) fn fits(&self, limits: &wgpu::Limits) -> bool {
        self.extent.width().max(self.extent.height()) <= limits.max_texture_dimension_2d
            && CONTROL_BYTES <= limits.max_uniform_buffer_binding_size
    }
}

pub(crate) struct LightRaysGpu {
    bindings: wgpu::BindGroupLayout,
    extract: wgpu::RenderPipeline,
    reduce: wgpu::RenderPipeline,
    shade: wgpu::RenderPipeline,
}

impl LightRaysGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(include_str!("light_rays.wgsl").into()),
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
                        min_binding_size: wgpu::BufferSize::new(CONTROL_BYTES),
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
        let pipeline = |entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_light_rays"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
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
        Self {
            bindings,
            extract: pipeline("fs_emission"),
            reduce: pipeline("fs_emission_reduce"),
            shade: pipeline("fs_light_rays"),
        }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        plan: &LightRaysGpuPlan,
    ) -> Result<(), EffectSpatialGpuError> {
        let width = plan.extent.width();
        let height = plan.extent.height();
        if !plan.fits(&device.limits())
            || plan.working_bytes > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || [source, destination].into_iter().any(|texture| {
                texture.format() != FORMAT || (texture.width(), texture.height()) != (width, height)
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "light_rays_working_set",
            ));
        }
        let source = source.create_view(&wgpu::TextureViewDescriptor::default());
        let destination = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let emitter = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(LABEL),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: plan.mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let payload = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(&plan.payload),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mip_layer = |level| {
            emitter.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let mut previous = mip_layer(0);
        self.draw(
            device,
            encoder,
            &self.extract,
            [&source, &source, &previous],
            &payload,
        );
        for level in 1..plan.mips {
            let next = mip_layer(level);
            self.draw(
                device,
                encoder,
                &self.reduce,
                [&source, &previous, &next],
                &payload,
            );
            previous = next;
        }
        let all_mips = emitter.create_view(&wgpu::TextureViewDescriptor::default());
        self.draw(
            device,
            encoder,
            &self.shade,
            [&source, &all_mips, &destination],
            &payload,
        );
        Ok(())
    }

    fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        [original, emitter, destination]: [&wgpu::TextureView; 3],
        payload: &wgpu::Buffer,
    ) {
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(original),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(emitter),
                },
                wgpu::BindGroupEntry { binding: 2, resource: payload.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(LABEL),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination,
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
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}
