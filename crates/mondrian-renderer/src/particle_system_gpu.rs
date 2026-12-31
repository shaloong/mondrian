//! Float32 particle compositing on a birth-ordered, actual-grid tile index.

use crate::{gpu_command::GpuCommandEncoder, spatial_pass_gpu::EffectSpatialGpuError};
use mondrian_effects::particle_system::wave_image::{ImageContour, EDGES, WORK_BYTES};
use mondrian_effects::{
    particle_system::{ParticleBlend, ParticleRaster, ParticleTileIndex, PARTICLE_TILE_SIZE},
    EffectFrameExtent,
};
use wgpu::util::DeviceExt as _;
mod image;

// The ordinary emitter and brush retain their 3-cell/48-byte records.
// A wave adds one cell for its folded edge, width and profile. A shared
// table of physical subpixel samples follows the wave records.
type Cell = [f32; 4];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ParticleUniform {
    physical_per_sample: [f32; 2],
    antialias_radius: f32,
    ellipse_aspect: f32,
    tile_cols: u32,
    tile_size: u32,
    blend: u32,
    particle_count: u32,
}

#[derive(Debug, PartialEq)]
pub(crate) struct ParticleGpuLayout {
    extent: EffectFrameExtent,
    physical_per_sample: [f32; 2],
    antialias_radius: f32,
    records: Vec<Cell>,
    count: u32,
    quality: u32,
    index: ParticleTileIndex,
    blend: ParticleBlend,
    cpu_coverage_pixels: u64,
    textured: bool,
    image: Option<ImageContour>,
}

impl ParticleGpuLayout {
    pub(crate) fn new(
        raster: &ParticleRaster,
        index: ParticleTileIndex,
        blend: ParticleBlend,
        textured: bool,
    ) -> Result<Self, EffectSpatialGpuError> {
        let wave = blend == ParticleBlend::WaveIsolate;
        let samples = raster.wave_samples();
        let stride = if wave { 4 } else { 3 };
        let count = u32::try_from(raster.particles().len())
            .map_err(|_| EffectSpatialGpuError::UnsupportedPass("particle_record_count"))?;
        let quality = samples.len().max(1) as u32;
        let mut records = Vec::new();
        if count > 0 {
            let len = raster
                .particles()
                .len()
                .checked_mul(stride)
                .and_then(|n| n.checked_add(samples.len()))
                .and_then(|n| n.checked_add(raster.wave_segments().len()))
                .ok_or(EffectSpatialGpuError::UnsupportedPass(
                    "particle_record_count",
                ))?;
            records.try_reserve_exact(len).map_err(|_| {
                EffectSpatialGpuError::UnsupportedPass("particle_record_allocation")
            })?;
            for p in raster.particles() {
                if wave != p.wave.is_some() {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "particle_wave_layout",
                    ));
                }
                let brush_or_quality = if wave {
                    quality as f32
                } else {
                    p.brush_hardness.unwrap_or(-1.0)
                };
                let scale = if textured { p.texture_scale() } else { [0.; 2] };
                records.extend([
                    [p.center[0], p.center[1], p.radius, brush_or_quality],
                    [
                        p.orientation[0],
                        p.orientation[1],
                        p.wave.map_or(scale[0], |w| w.half_angle),
                        if wave {
                            p.path[1] as f32 * if p.reflected { -1. } else { 1. }
                        } else {
                            scale[1]
                        },
                    ],
                    p.color,
                ]);
                if let Some(w) = p.wave {
                    records.push([
                        if p.path[1] == 0 {
                            p.wave_edge[0]
                        } else {
                            p.path[0] as f32
                        },
                        p.wave_edge[1],
                        w.half_width,
                        f32::from(w.profile as u8),
                    ]);
                }
            }
            records.extend_from_slice(samples);
            records.extend_from_slice(raster.wave_segments());
        }
        let cpu_coverage_pixels = raster
            .particles()
            .iter()
            .map(|p| u64::from(p.bounds.width()) * u64::from(p.bounds.height()))
            .sum();
        Ok(Self {
            extent: raster.extent(),
            physical_per_sample: raster.physical_per_sample(),
            antialias_radius: raster.antialias_radius(),
            records,
            count,
            quality: quality * raster.wave_distance_cost(),
            index,
            blend,
            cpu_coverage_pixels,
            textured,
            image: raster.wave_image(),
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.records.is_empty() && !self.blend.clears_unpainted()
    }

    fn storage_bytes(&self) -> [u64; 2] {
        [
            (self.records.len().max(3) * std::mem::size_of::<Cell>()) as u64,
            (self.index.words().len().max(1) * std::mem::size_of::<u32>()) as u64,
        ]
    }

    pub(crate) fn payload_bytes(&self) -> u64 {
        if self.is_empty() {
            0
        } else {
            self.storage_bytes().into_iter().sum::<u64>()
                + std::mem::size_of::<ParticleUniform>() as u64
                + if self.image.is_some() {
                    WORK_BYTES + size_of::<image::Controls>() as u64
                } else {
                    0
                }
                + if self.textured {
                    std::mem::size_of::<[Cell; 2]>() as u64
                } else {
                    0
                }
        }
    }

    pub(crate) fn coverage_work(&self) -> (u64, u64) {
        let offsets = self.index.words().first().copied().unwrap_or(0);
        let entries = self.index.words().len() as u64 - u64::from(offsets);
        let device_tests = entries * u64::from(self.quality) * u64::from(PARTICLE_TILE_SIZE).pow(2);
        let cpu_tests = if self.blend == ParticleBlend::WaveIsolate {
            device_tests
        } else {
            self.cpu_coverage_pixels
        };
        (device_tests, cpu_tests)
    }

    pub(crate) fn check_limits(&self, limits: &wgpu::Limits) -> Result<(), EffectSpatialGpuError> {
        if self.is_empty() {
            return Ok(());
        }
        let binding_limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        let uniform_bytes = std::mem::size_of::<ParticleUniform>() as u64;
        if limits.max_storage_buffers_per_shader_stage < 2
            || (self.image.is_some()
                && (WORK_BYTES > binding_limit
                    || size_of::<image::Controls>() as u64
                        > limits.max_uniform_buffer_binding_size
                    || limits.max_compute_invocations_per_workgroup < 64
                    || limits.max_compute_workgroup_size_x < 8
                    || limits.max_compute_workgroup_size_y < 8))
            || uniform_bytes > limits.max_uniform_buffer_binding_size
            || uniform_bytes > limits.max_buffer_size
            || self.storage_bytes().iter().any(|&bytes| bytes > binding_limit)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "particle_system_storage",
            ));
        }
        Ok(())
    }
}

pub(crate) struct ParticleGpu {
    image: std::sync::OnceLock<image::ImageTrace>,
    pipeline: wgpu::RenderPipeline,
    bindings: wgpu::BindGroupLayout,
}

impl ParticleGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mondrian.particle-system.shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("float_pair.wgsl"),
                    "\n",
                    include_str!("picture_sampling.wgsl"),
                    "\n",
                    include_str!("particle_system.wgsl")
                )
                .into(),
            ),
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
            label: Some("mondrian.particle-system.bindings"),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                buffer(1, wgpu::BufferBindingType::Uniform),
                buffer(5, wgpu::BufferBindingType::Uniform),
                buffer(2, wgpu::BufferBindingType::Storage { read_only: true }),
                buffer(3, wgpu::BufferBindingType::Storage { read_only: true }),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mondrian.particle-system.layout"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mondrian.particle-system.pipeline"),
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
                    format: wgpu::TextureFormat::Rgba32Float,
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
        Self {
            pipeline,
            bindings,
            image: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        layout: &ParticleGpuLayout,
        texture: Option<crate::multi_source_gpu::SourceRaster<'_>>,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = layout.extent;
        if layout.is_empty()
            || texture.is_some() != layout.textured
            || texture.is_some_and(|t| {
                let tex = t.texture;
                tex.dimension() != wgpu::TextureDimension::D2
                    || tex.depth_or_array_layers() != 1
                    || tex.sample_count() != 1
                    || tex.format() != wgpu::TextureFormat::Rgba32Float
                    || !tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
                    || !t.transform.into_iter().all(f32::is_finite)
            })
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
            || [source, destination].into_iter().any(|texture| {
                texture.width() != extent.width()
                    || texture.height() != extent.height()
                    || texture.depth_or_array_layers() != 1
                    || texture.sample_count() != 1
                    || texture.dimension() != wgpu::TextureDimension::D2
                    || texture.format() != wgpu::TextureFormat::Rgba32Float
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "particle_system_raster",
            ));
        }
        layout.check_limits(&device.limits())?;
        let uniforms = ParticleUniform {
            physical_per_sample: layout.physical_per_sample,
            antialias_radius: layout.antialias_radius,
            ellipse_aspect: mondrian_effects::particle_system::PARTICLE_ELLIPSE_ASPECT,
            tile_cols: layout.index.columns(),
            tile_size: PARTICLE_TILE_SIZE,
            blend: layout.blend.gpu_code(),
            particle_count: layout.count,
        };
        let upload = |label, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let uniform = upload(
            "mondrian.particle-system.uniform",
            bytemuck::bytes_of(&uniforms),
            wgpu::BufferUsages::UNIFORM,
        );
        // Procedural particles have a zero UV scale, so the shader never
        // reads this binding. Alias the existing 32-byte controls in that case.
        let map = texture.map(|t| {
            let [a, b, c, d, e, f] = t.transform;
            let rows = [[a, b, c, 0.], [d, e, f, 0.]];
            upload(
                "mondrian.particle-system.affine",
                bytemuck::bytes_of(&rows),
                wgpu::BufferUsages::UNIFORM,
            )
        });
        let placeholder = [[0.0; 4]; 3];
        let records = upload(
            "mondrian.particle-system.live",
            bytemuck::cast_slice(if layout.records.is_empty() {
                &placeholder
            } else {
                &layout.records
            }),
            wgpu::BufferUsages::STORAGE,
        );
        let index = upload(
            "mondrian.particle-system.tiles",
            bytemuck::cast_slice(if layout.index.words().is_empty() {
                &[0]
            } else {
                layout.index.words()
            }),
            wgpu::BufferUsages::STORAGE,
        );
        let input = source.create_view(&Default::default());
        let picture = texture.map(|t| t.texture.create_view(&Default::default()));
        if let (Some(settings), Some(picture), Some(input)) =
            (layout.image, picture.as_ref(), texture)
            && layout.count > 0
        {
            let base = layout.records.len().checked_sub(EDGES).ok_or(
                EffectSpatialGpuError::UnsupportedPass("wave_contour_storage"),
            )?;
            let cells = settings.cells(
                [input.texture.width(), input.texture.height()],
                input.transform,
                base as u32,
            );
            self.image
                .get_or_init(|| image::ImageTrace::new(device))
                .record(device, encoder, picture, &records, &cells);
        }
        let output = destination.create_view(&Default::default());
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mondrian.particle-system.bind-group"),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&input),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(
                        picture.as_ref().unwrap_or(&input),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: map.as_ref().unwrap_or(&uniform).as_entire_binding(),
                },
                wgpu::BindGroupEntry { binding: 1, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: records.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: index.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mondrian.particle-system.pass"),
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
