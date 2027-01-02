//! Float32 lightning rasterization and optional current-frame alpha influence.

use crate::{gpu_command::GpuCommandEncoder, spatial_pass_gpu::EffectSpatialGpuError};
use mondrian_effects::advanced_lightning::{
    AdvancedLightningGrade, LightningGpuControls, LightningGpuGeometry,
    LIGHTNING_GPU_OBSTACLE_BYTES, LIGHTNING_GPU_STATIC_BYTES,
};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.advanced-lightning";
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const VERTICES_PER_GROUP: u32 = 64;

pub(crate) fn geometry_bytes(
    grade: AdvancedLightningGrade,
    limits: &wgpu::Limits,
) -> Result<u64, EffectSpatialGpuError> {
    let [storage_per_stage, largest_buffer, working_bytes] = if grade.requires_gpu_obstacles() {
        if !supports_obstacle_compute(limits) {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "advanced_lightning_compute_limits",
            ));
        }
        [6, 4096 * 7 * 32, LIGHTNING_GPU_OBSTACLE_BYTES]
    } else {
        [2, 2048 * 32, LIGHTNING_GPU_STATIC_BYTES]
    };
    if storage_per_stage > u64::from(limits.max_storage_buffers_per_shader_stage)
        || largest_buffer > limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
        || 96 > limits.max_uniform_buffer_binding_size
    {
        return Err(EffectSpatialGpuError::UnsupportedPass(
            "advanced_lightning_storage_limits",
        ));
    }
    Ok(working_bytes)
}

fn supports_obstacle_compute(limits: &wgpu::Limits) -> bool {
    limits.max_storage_buffers_per_shader_stage >= 6
        && limits.max_compute_workgroup_size_x >= VERTICES_PER_GROUP
        && limits.max_compute_invocations_per_workgroup >= VERTICES_PER_GROUP
        && limits.max_compute_workgroups_per_dimension >= 4096 / VERTICES_PER_GROUP
}

pub(crate) struct AdvancedLightningGpu {
    field_layout: wgpu::BindGroupLayout,
    field: wgpu::RenderPipeline,
    obstacle: Option<ObstaclePipelines>,
}

struct ObstaclePipelines {
    selection_layout: wgpu::BindGroupLayout,
    choose: wgpu::ComputePipeline,
    propagate: wgpu::ComputePipeline,
    geometry_layout: wgpu::BindGroupLayout,
    geometry: wgpu::ComputePipeline,
}

struct ShadingGeometry {
    segments: wgpu::Buffer,
    bounds: wgpu::Buffer,
}

impl AdvancedLightningGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let field_layout = bind_group_layout(
            device,
            &[
                texture_layout(0, fragment),
                uniform_layout(1, fragment),
                storage_layout(2, fragment, true),
                storage_layout(3, fragment, true),
            ],
        );
        let layout = pipeline_layout(device, &field_layout);
        let module = shader(device, include_str!("advanced_lightning_field.wgsl"));
        let field = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(LABEL),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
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
        let obstacle =
            supports_obstacle_compute(&device.limits()).then(|| ObstaclePipelines::new(device));
        Self { field_layout, field, obstacle }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        controls: LightningGpuControls,
    ) -> Result<(), EffectSpatialGpuError> {
        if source.width() != destination.width()
            || source.height() != destination.height()
            || [source, destination].iter().any(|value| {
                value.format() != FORMAT
                    || value.sample_count() != 1
                    || value.depth_or_array_layers() != 1
            })
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "advanced_lightning_raster",
            ));
        }
        let input = source.create_view(&wgpu::TextureViewDescriptor::default());
        let output = destination.create_view(&wgpu::TextureViewDescriptor::default());
        let geometry = match controls.geometry {
            LightningGpuGeometry::Ready { segments, bounds } => ShadingGeometry {
                segments: storage(device, bytemuck::cast_slice(&segments), 32)?,
                bounds: storage(device, bytemuck::cast_slice(&bounds), 16)?,
            },
            LightningGpuGeometry::Resolve {
                obstacle,
                setup,
                candidates,
                vertices,
                chains,
                styles,
            } => {
                let pipelines = self.obstacle.as_ref().ok_or(
                    EffectSpatialGpuError::UnsupportedPass("advanced_lightning_compute_limits"),
                )?;
                let recipe = ObstacleRecipe {
                    obstacle,
                    setup,
                    candidates,
                    vertices,
                    chains,
                    styles,
                };
                pipelines.record(device, encoder, &input, recipe)?
            }
        };
        let shading = uniform(device, bytemuck::cast_slice(&controls.shading), 96)?;
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.field_layout,
            entries: &[
                texture_entry(0, &input),
                buffer_entry(1, &shading),
                buffer_entry(2, &geometry.segments),
                buffer_entry(3, &geometry.bounds),
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(LABEL),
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
        pass.set_pipeline(&self.field);
        pass.set_bind_group(0, &binding, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

struct ObstacleRecipe {
    obstacle: [u32; 4],
    setup: [u32; 4],
    candidates: Vec<[u32; 8]>,
    vertices: Vec<[u32; 2]>,
    chains: Vec<[u32; 4]>,
    styles: Vec<[u32; 4]>,
}

impl ObstaclePipelines {
    fn new(device: &wgpu::Device) -> Self {
        let compute = wgpu::ShaderStages::COMPUTE;
        let selection_layout = bind_group_layout(
            device,
            &[
                uniform_layout(0, compute),
                texture_layout(1, compute),
                storage_layout(2, compute, true),
                storage_layout(3, compute, true),
                storage_layout(4, compute, true),
                storage_layout(5, compute, false),
            ],
        );
        let geometry_layout = bind_group_layout(
            device,
            &[
                uniform_layout(0, compute),
                storage_layout(1, compute, true),
                storage_layout(2, compute, true),
                storage_layout(3, compute, true),
                storage_layout(4, compute, false),
                storage_layout(5, compute, false),
                storage_layout(6, compute, false),
            ],
        );
        let selection = shader(device, include_str!("advanced_lightning_obstacle.wgsl"));
        let assembly = shader(device, include_str!("advanced_lightning_geometry.wgsl"));
        let selection_pipeline_layout = pipeline_layout(device, &selection_layout);
        let geometry_pipeline_layout = pipeline_layout(device, &geometry_layout);
        let pipeline = |module, layout, entry_point| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(LABEL),
                layout: Some(layout),
                module,
                entry_point: Some(entry_point),
                cache: None,
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            })
        };
        Self {
            selection_layout,
            choose: pipeline(&selection, &selection_pipeline_layout, "choose_vertices"),
            propagate: pipeline(
                &selection,
                &selection_pipeline_layout,
                "propagate_attachments",
            ),
            geometry_layout,
            geometry: pipeline(&assembly, &geometry_pipeline_layout, "prepare_field"),
        }
    }

    fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::TextureView,
        recipe: ObstacleRecipe,
    ) -> Result<ShadingGeometry, EffectSpatialGpuError> {
        let vertex_count = recipe.obstacle[0];
        let groups = vertex_count.div_ceil(VERTICES_PER_GROUP);
        if groups > device.limits().max_compute_workgroups_per_dimension {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "advanced_lightning_dispatch_limits",
            ));
        }
        let obstacle = uniform(device, bytemuck::bytes_of(&recipe.obstacle), 16)?;
        let setup = uniform(device, bytemuck::bytes_of(&recipe.setup), 16)?;
        let candidates = storage(device, bytemuck::cast_slice(&recipe.candidates), 32)?;
        let vertices = storage(device, bytemuck::cast_slice(&recipe.vertices), 8)?;
        let chains = storage(device, bytemuck::cast_slice(&recipe.chains), 16)?;
        let styles = storage(device, bytemuck::cast_slice(&recipe.styles), 16)?;
        let selected = scratch(device, u64::from(vertex_count.max(1)) * 16)?;
        let energy = scratch(device, u64::from(vertex_count.max(1)) * 4)?;
        let segments = scratch(device, u64::from(recipe.setup[2].max(1)) * 32)?;
        let bounds = scratch(device, u64::from(recipe.setup[1]) * 32)?;
        let selection_bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.selection_layout,
            entries: &[
                buffer_entry(0, &obstacle),
                texture_entry(1, source),
                buffer_entry(2, &candidates),
                buffer_entry(3, &vertices),
                buffer_entry(4, &chains),
                buffer_entry(5, &selected),
            ],
        });
        let geometry_bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.geometry_layout,
            entries: &[
                buffer_entry(0, &setup),
                buffer_entry(1, &selected),
                buffer_entry(2, &styles),
                buffer_entry(3, &chains),
                buffer_entry(4, &energy),
                buffer_entry(5, &segments),
                buffer_entry(6, &bounds),
            ],
        });
        if groups != 0 {
            dispatch(encoder, &self.choose, &selection_bindings, groups);
            dispatch(encoder, &self.propagate, &selection_bindings, 1);
        }
        dispatch(encoder, &self.geometry, &geometry_bindings, 1);
        Ok(ShadingGeometry { segments, bounds })
    }
}

fn dispatch(
    encoder: &mut dyn GpuCommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    group: &wgpu::BindGroup,
    groups: u32,
) {
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some(LABEL),
        timestamp_writes: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[]);
    pass.dispatch_workgroups(groups, 1, 1);
}

fn shader(device: &wgpu::Device, source: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(LABEL),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

fn bind_group_layout(
    device: &wgpu::Device,
    entries: &[wgpu::BindGroupLayoutEntry],
) -> wgpu::BindGroupLayout {
    device
        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(LABEL), entries })
}

fn pipeline_layout(device: &wgpu::Device, binding: &wgpu::BindGroupLayout) -> wgpu::PipelineLayout {
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(LABEL),
        bind_group_layouts: &[Some(binding)],
        immediate_size: 0,
    })
}

fn texture_layout(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        count: None,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
    }
}

fn buffer_layout(
    binding: u32,
    visibility: wgpu::ShaderStages,
    ty: wgpu::BufferBindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        count: None,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    }
}

fn uniform_layout(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    buffer_layout(binding, visibility, wgpu::BufferBindingType::Uniform)
}

fn storage_layout(
    binding: u32,
    visibility: wgpu::ShaderStages,
    read_only: bool,
) -> wgpu::BindGroupLayoutEntry {
    buffer_layout(
        binding,
        visibility,
        wgpu::BufferBindingType::Storage { read_only },
    )
}

fn texture_entry(binding: u32, view: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    }
}

fn buffer_entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource: buffer.as_entire_binding() }
}

fn uniform(
    device: &wgpu::Device,
    bytes: &[u8],
    size: u64,
) -> Result<wgpu::Buffer, EffectSpatialGpuError> {
    if size > device.limits().max_uniform_buffer_binding_size
        || size > device.limits().max_buffer_size
    {
        return Err(EffectSpatialGpuError::UnsupportedPass(
            "advanced_lightning_uniform_limits",
        ));
    }
    debug_assert_eq!(bytes.len() as u64, size);
    Ok(
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        }),
    )
}

fn storage(
    device: &wgpu::Device,
    bytes: &[u8],
    stride: u64,
) -> Result<wgpu::Buffer, EffectSpatialGpuError> {
    if bytes.is_empty() {
        return scratch(device, stride);
    }
    check_storage_size(device, bytes.len() as u64)?;
    Ok(
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytes,
            usage: wgpu::BufferUsages::STORAGE,
        }),
    )
}

fn scratch(device: &wgpu::Device, size: u64) -> Result<wgpu::Buffer, EffectSpatialGpuError> {
    check_storage_size(device, size)?;
    Ok(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(LABEL),
        size,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    }))
}

fn check_storage_size(device: &wgpu::Device, size: u64) -> Result<(), EffectSpatialGpuError> {
    let limits = device.limits();
    if size > limits.max_storage_buffer_binding_size || size > limits.max_buffer_size {
        return Err(EffectSpatialGpuError::UnsupportedPass(
            "advanced_lightning_storage_limits",
        ));
    }
    Ok(())
}
