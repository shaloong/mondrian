//! Record the lens aperture over the layer's associated-color pyramid.

use crate::{gpu_command::GpuCommandEncoder, spatial_pass_gpu::EffectSpatialGpuError};
use mondrian_core::ImageSampling;
use mondrian_effects::{
    camera_lens_blur::LensFocusMapGrid, EffectFrameExtent, EffectGpuSpatialPass, EffectRasterStage,
};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.camera-lens-blur";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const CONTROL_BYTES: u64 = 128;
const TAP_BYTES: u64 = 16;
const MAX_TAP_BYTES: u64 = 120 * TAP_BYTES;

pub(crate) struct LensBlurGpuBudget {
    pub(crate) mips: u32,
    pub(crate) draw_pixels: u64,
    pub(crate) scratch_bytes: u64,
    pub(crate) working_bytes: u64,
}

impl LensBlurGpuBudget {
    pub(crate) fn new(
        pass: &EffectGpuSpatialPass,
        extent: EffectFrameExtent,
        limits: &wgpu::Limits,
    ) -> Result<Self, EffectSpatialGpuError> {
        let EffectGpuSpatialPass::CameraLensBlur { grade, sampling, .. } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        if sampling.is_none() {
            return Err(EffectSpatialGpuError::MissingImageSampling);
        }
        Self::for_grade(**grade, extent, limits)
    }

    pub(crate) fn for_grade(
        grade: mondrian_effects::CameraLensBlurGrade,
        extent: EffectFrameExtent,
        limits: &wgpu::Limits,
    ) -> Result<Self, EffectSpatialGpuError> {
        if extent.is_empty() {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        if extent.width().max(extent.height()) > limits.max_texture_dimension_2d
            || CONTROL_BYTES > limits.max_uniform_buffer_binding_size
            || MAX_TAP_BYTES > limits.max_storage_buffer_binding_size
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "camera_lens_blur_device_limits",
            ));
        }
        let pixels = u64::from(extent.width()) * u64::from(extent.height());
        let pyramid = grade.pyramid_pixel_count(extent);
        let scratch_bytes =
            pyramid.saturating_mul(16).saturating_add(CONTROL_BYTES + MAX_TAP_BYTES);
        Ok(Self {
            mips: grade.mip_levels(extent),
            draw_pixels: pixels.saturating_add(pyramid),
            scratch_bytes,
            working_bytes: pixels.saturating_mul(32).saturating_add(scratch_bytes),
        })
    }
}

pub(crate) struct LensBlurInputs<'a> {
    pub(crate) source: &'a wgpu::Texture,
    pub(crate) destination: &'a wgpu::Texture,
    pub(crate) raster_stage: EffectRasterStage,
    pub(crate) auxiliary: Option<(&'a wgpu::Texture, ImageSampling, [f32; 6])>,
}

pub(crate) struct CameraLensBlurGpu {
    bindings: wgpu::BindGroupLayout,
    extract: wgpu::RenderPipeline,
    reduce: wgpu::RenderPipeline,
    shade: wgpu::RenderPipeline,
}

impl CameraLensBlurGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("float_pair.wgsl"),
                    "\n",
                    include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                    "\n",
                    include_str!("native_depth.wgsl"),
                    "\n",
                    include_str!("camera_lens_blur.wgsl"),
                )
                .into(),
            ),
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
        let buffer = |binding, ty, bytes| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(bytes),
            },
            count: None,
        };
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(LABEL),
            entries: &[
                texture(0),
                texture(1),
                texture(2),
                buffer(3, wgpu::BufferBindingType::Uniform, CONTROL_BYTES),
                buffer(
                    4,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    TAP_BYTES,
                ),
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
                    entry_point: Some("vs_lens"),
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
            extract: pipeline("fs_lens_prepare"),
            reduce: pipeline("fs_lens_reduce"),
            shade: pipeline("fs_lens_blur"),
        }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        inputs: LensBlurInputs<'_>,
    ) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::CameraLensBlur { grade, sampling, auxiliary, .. } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let LensBlurInputs { source, destination, raster_stage, auxiliary: map } = inputs;
        let [width, height] = [source.width(), source.height()];
        let extent = EffectFrameExtent::new(width, height);
        let budget = LensBlurGpuBudget::new(pass, extent, &device.limits())?;
        let (primary_extent, stage) = raster_stage
            .bind(extent)
            .map_err(|_| EffectSpatialGpuError::UnsupportedPass("camera_lens_blur_grid"))?;
        if budget.working_bytes > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || source.format() != FORMAT
            || destination.format() != FORMAT
            || (destination.width(), destination.height()) != (width, height)
            || map.is_some_and(|(map, _, t)| {
                map.format() != FORMAT || !t.into_iter().all(f32::is_finite)
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "camera_lens_blur_working_set",
            ));
        }
        if auxiliary.is_some() != map.is_some() {
            return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
        }
        if grade.uses_source_z()
            && (*auxiliary != Some(grade.auxiliary_sampling())
                || map
                    .is_none_or(|(_, _, transform)| transform != mondrian_effects::IDENTITY_AFFINE))
        {
            return Err(EffectSpatialGpuError::UnsupportedPass("native_depth_grid"));
        }
        let map_grid =
            map.zip(*auxiliary)
                .map(|((map, sampling, transform), policy)| LensFocusMapGrid {
                    extent: EffectFrameExtent::new(map.width(), map.height()),
                    sampling,
                    transform,
                    policy,
                });
        let controls = grade.gpu_controls(primary_extent, stage, sampling, map_grid);
        let source = source.create_view(&wgpu::TextureViewDescriptor::default());
        let destination = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let map_view =
            map.map(|(map, _, _)| map.create_view(&wgpu::TextureViewDescriptor::default()));
        let map_view = map_view.as_ref().unwrap_or(&source);
        let pyramid = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(LABEL),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: budget.mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let buffer = |contents, usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents,
                usage,
            })
        };
        let uniform = buffer(
            bytemuck::cast_slice(&controls.cells),
            wgpu::BufferUsages::UNIFORM,
        );
        let taps = buffer(
            bytemuck::cast_slice(&controls.taps),
            wgpu::BufferUsages::STORAGE,
        );
        let view = |base_mip_level| {
            pyramid.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let mut previous = view(0);
        self.draw(
            device,
            encoder,
            &self.extract,
            [&source, &source, map_view, &previous],
            [&uniform, &taps],
        );
        for level in 1..budget.mips {
            let current = view(level);
            self.draw(
                device,
                encoder,
                &self.reduce,
                [&source, &previous, map_view, &current],
                [&uniform, &taps],
            );
            previous = current;
        }
        let emission = pyramid.create_view(&wgpu::TextureViewDescriptor::default());
        self.draw(
            device,
            encoder,
            &self.shade,
            [&source, &emission, map_view, &destination],
            [&uniform, &taps],
        );
        Ok(())
    }

    fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        [source, emission, map, output]: [&wgpu::TextureView; 4],
        [uniform, taps]: [&wgpu::Buffer; 2],
    ) {
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(emission),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(map),
                },
                wgpu::BindGroupEntry { binding: 3, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: taps.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(LABEL),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: output,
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
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
}
