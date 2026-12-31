//! Direct Float32 path painting from the shared extent-bound geometry payload.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::{mask_path_stroke::MaskPathStrokeLayout, EffectPixelRoi};
use wgpu::util::DeviceExt as _;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct StrokeUniform {
    ink: [f32; 4],
    profile: [f32; 4],
    pixel_scale: [f32; 2],
    pixel_origin: [u32; 2],
    control: [u32; 4],
}

#[derive(Debug, PartialEq)]
pub(crate) enum StrokeLayout {
    Brush(MaskPathStrokeLayout),
    Dashes(mondrian_effects::contour_lights::ContourLightsPathLayout),
}

impl StrokeLayout {
    /// Both path renderers share a raster contract and a uniform plus two
    /// read-only geometry bindings. Each owns a distinct shader and layout.
    pub(crate) fn prepare(
        pass: &mondrian_effects::EffectGpuSpatialPass,
        extent: mondrian_effects::EffectFrameExtent,
    ) -> Result<Option<Self>, String> {
        use mondrian_effects::{ContourLightsControlledError, EffectGpuSpatialPass};
        match pass {
            EffectGpuSpatialPass::MaskPathStroke { geometry, sampling } => {
                let sampling = sampling
                    .ok_or_else(|| "actual source image sampling was not bound".to_owned())?;
                geometry
                    .prepare(
                        extent,
                        sampling,
                        &mondrian_core::ExecutionCancellationToken::new(),
                    )
                    .map(|layout| Some(Self::Brush(layout)))
                    .map_err(|error| error.to_string())
            }
            EffectGpuSpatialPass::ContourLightsPath { grade, masks } => {
                mondrian_effects::contour_lights::ContourLightsPathLayout::prepare(
                    extent,
                    **grade,
                    masks,
                    &mut || Ok::<_, std::convert::Infallible>(()),
                )
                .map(|layout| Some(Self::Dashes(layout)))
                .map_err(|error| match error {
                    ContourLightsControlledError::ContourLights(error) => error.to_string(),
                    ContourLightsControlledError::Checkpoint(never) => match never {},
                })
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Brush(path) => path.is_empty(),
            Self::Dashes(path) => path.is_empty(),
        }
    }
    fn extent(&self) -> mondrian_effects::EffectFrameExtent {
        match self {
            Self::Brush(path) => path.extent(),
            Self::Dashes(path) => path.extent(),
        }
    }
    fn shader(&self) -> &'static str {
        match self {
            Self::Brush(_) => include_str!("mask_path_stroke.wgsl"),
            Self::Dashes(_) => concat!(
                include_str!("contour_lights_path_math.wgsl"),
                include_str!("contour_lights_path.wgsl")
            ),
        }
    }
    fn uniform_bytes(&self) -> u64 {
        match self {
            Self::Brush(_) => size_of::<StrokeUniform>() as u64,
            Self::Dashes(_) => size_of::<[[u32; 4]; 6]>() as u64,
        }
    }
}

pub(crate) fn check_limits(
    layout: &StrokeLayout,
    limits: &wgpu::Limits,
) -> Result<(), EffectSpatialGpuError> {
    if layout.is_empty() {
        return Ok(());
    }
    let binding_limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
    let uniform_bytes = layout.uniform_bytes();
    if limits.max_storage_buffers_per_shader_stage < 2
        || uniform_bytes > limits.max_uniform_buffer_binding_size
        || uniform_bytes > limits.max_buffer_size
        || geometry_binding_bytes(layout).into_iter().any(|bytes| bytes > binding_limit)
    {
        return Err(EffectSpatialGpuError::UnsupportedPass(
            "mask_path_stroke_storage",
        ));
    }
    Ok(())
}

/// Charged GPU bytes, including both geometry bindings and the uniform.
pub(crate) fn payload_bytes(layout: &StrokeLayout) -> u64 {
    if layout.is_empty() {
        0
    } else {
        geometry_binding_bytes(layout).into_iter().sum::<u64>() + layout.uniform_bytes()
    }
}

fn geometry_binding_bytes(layout: &StrokeLayout) -> [u64; 2] {
    match layout {
        StrokeLayout::Brush(path) => {
            let [primitives, nodes] = path.gpu_storage_bytes();
            [primitives.max(16), nodes.max(32)]
        }
        StrokeLayout::Dashes(path) => [
            size_of_val(path.tile_words()) as u64,
            size_of_val(path.edge_words()) as u64,
        ],
    }
}

pub(crate) struct MaskPathStrokeGpu {
    pipeline: wgpu::RenderPipeline,
    bindings: wgpu::BindGroupLayout,
}

impl MaskPathStrokeGpu {
    pub(crate) fn new(device: &wgpu::Device, layout: &StrokeLayout) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mondrian.mask-path-stroke.shader"),
            source: wgpu::ShaderSource::Wgsl(layout.shader().into()),
        });
        let buffer = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mondrian.mask-path-stroke.bindings"),
            entries: &[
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
                buffer(1, wgpu::BufferBindingType::Uniform),
                buffer(2, wgpu::BufferBindingType::Storage { read_only: true }),
                buffer(3, wgpu::BufferBindingType::Storage { read_only: true }),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mondrian.mask-path-stroke.layout"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mondrian.mask-path-stroke.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba32Float,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, bindings }
    }

    /// Both textures are local to `roi`; geometry and pixel centers stay in
    /// the layout's full input grid. Production currently supplies a full ROI.
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        layout: &StrokeLayout,
        roi: EffectPixelRoi,
    ) -> Result<(), EffectSpatialGpuError> {
        debug_assert!(!layout.is_empty());
        let extent = layout.extent();
        if roi.is_empty()
            || u64::from(roi.x()) + u64::from(roi.width()) > u64::from(extent.width())
            || u64::from(roi.y()) + u64::from(roi.height()) > u64::from(extent.height())
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
            || [source, destination].into_iter().any(|texture| {
                texture.width() != roi.width()
                    || texture.height() != roi.height()
                    || texture.depth_or_array_layers() != 1
                    || texture.sample_count() != 1
                    || texture.dimension() != wgpu::TextureDimension::D2
                    || texture.format() != wgpu::TextureFormat::Rgba32Float
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "mask_path_stroke_raster",
            ));
        }
        check_limits(layout, &device.limits())?;
        let (uniform, nodes, primitives) = match layout {
            StrokeLayout::Brush(layout) => {
                let grade = layout.grade();
                let (control, ink, _) = grade.gpu_controls();
                let uniform = StrokeUniform {
                    ink,
                    profile: [grade.radius(), grade.solid(), grade.softness(), 0.0],
                    pixel_scale: layout.pixel_scale(),
                    pixel_origin: [roi.x(), roi.y()],
                    control: [
                        control[0],
                        layout.nodes().len() as u32,
                        u32::from(layout.isolates_coverage()),
                        0,
                    ],
                };
                let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mondrian.mask-path-stroke.uniform"),
                    contents: bytemuck::bytes_of(&uniform),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                // Pack into mapped GPU buffers directly: no coverage image or second
                // CPU-side geometry allocation. Alignment of Rust types is immaterial.
                let nodes = upload_words(
                    device,
                    "mondrian.mask-path-stroke.nodes",
                    layout.nodes().iter().map(|node| node.storage_words()),
                )?;
                let primitives = upload_words(
                    device,
                    "mondrian.mask-path-stroke.primitives",
                    layout
                        .primitives()
                        .iter()
                        .map(|primitive| primitive.endpoints.map(f32::to_bits)),
                )?;
                (uniform, nodes, primitives)
            }
            StrokeLayout::Dashes(layout) => {
                let upload = |label, contents, usage| {
                    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some(label),
                        contents,
                        usage,
                    })
                };
                (
                    upload(
                        "mondrian.dashes.uniform",
                        bytemuck::bytes_of(&layout.controls([roi.x(), roi.y()])),
                        wgpu::BufferUsages::UNIFORM,
                    ),
                    upload(
                        "mondrian.dashes.tiles",
                        bytemuck::cast_slice(layout.tile_words()),
                        wgpu::BufferUsages::STORAGE,
                    ),
                    upload(
                        "mondrian.dashes.edges",
                        bytemuck::cast_slice(layout.edge_words()),
                        wgpu::BufferUsages::STORAGE,
                    ),
                )
            }
        };
        let input = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mondrian.mask-path-stroke.bind-group"),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&input),
                },
                wgpu::BindGroupEntry { binding: 1, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: nodes.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: primitives.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mondrian.mask-path-stroke.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output,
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
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bindings, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

fn upload_words<const N: usize>(
    device: &wgpu::Device,
    label: &str,
    rows: impl ExactSizeIterator<Item = [u32; N]>,
) -> Result<wgpu::Buffer, EffectSpatialGpuError> {
    let row_bytes = std::mem::size_of::<[u32; N]>();
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (rows.len().max(1) * row_bytes) as u64,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: true,
    });
    {
        let mut mapped = buffer.slice(..).get_mapped_range_mut().map_err(|_| {
            EffectSpatialGpuError::UnsupportedPass("mask_path_stroke_storage_upload")
        })?;
        for (index, words) in rows.enumerate() {
            let start = index * row_bytes;
            mapped
                .slice(start..start + row_bytes)
                .copy_from_slice(bytemuck::cast_slice(&words));
        }
    }
    buffer.unmap();
    Ok(buffer)
}
