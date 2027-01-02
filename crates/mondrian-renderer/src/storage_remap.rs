use crate::{gpu_command::GpuCommandEncoder, spatial_pass_gpu::EffectSpatialGpuError};
use std::sync::OnceLock;
use wgpu::util::DeviceExt as _;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

/// A raster-indexed map must describe every row of its declared grid.
/// Variable-size packets are validated by the effect when it builds them.
enum Payload {
    Variable {
        minimum: u64,
    },
    /// Two same-grid input textures and a variable-size geometry buffer.
    Pair {
        minimum: u64,
    },
    Fixed(u64),
    Raster(fn(u32, u32) -> u64),
    /// A remap with an independently validated destination extent.
    OutputRaster(fn(u32, u32) -> u64),
}

impl Payload {
    fn bytes(&self, width: u32, height: u32) -> Option<u64> {
        match self {
            Self::Variable { .. } | Self::Pair { .. } => None,
            Self::Fixed(size) => Some(*size),
            Self::Raster(bytes) | Self::OutputRaster(bytes) => Some(bytes(width, height)),
        }
    }

    fn min_bytes(&self) -> u64 {
        match self {
            Self::Variable { minimum } | Self::Pair { minimum } => *minimum,
            Self::Fixed(size) => *size,
            Self::Raster(bytes) | Self::OutputRaster(bytes) => bytes(1, 1),
        }
    }
}

/// Unfiltered float inputs and a read-only buffer of effect-specific words.
/// Delay pipeline creation until the actual device admits the payload.
pub(crate) struct StorageRemap {
    label: &'static str,
    shader: &'static str,
    payload: Payload,
    format_error: &'static str,
    budget_error: &'static str,
    pipeline: OnceLock<wgpu::RenderPipeline>,
}

pub(crate) const MAGNIFY_SHADER: &str = concat!(
    include_str!("raster_pattern.wgsl"),
    "\n",
    include_str!("magnify.wgsl")
);

pub(crate) const SPLIT_SHADER: &str = concat!(
    include_str!("raster_pattern.wgsl"),
    "\n",
    include_str!("split.wgsl")
);

impl StorageRemap {
    pub(crate) fn pixel_burst() -> Self {
        Self {
            label: "mondrian.pixel-burst",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("float_pair.wgsl"),
                "\n",
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("pixel_burst.wgsl")
            ),
            payload: Payload::Variable { minimum: 44 * 4 },
            format_error: "pixel_burst_texture_format",
            budget_error: "pixel_burst_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn film_grain() -> Self {
        Self {
            label: "mondrian.film-grain",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("film_grain.wgsl")
            ),
            // The number of fields depends on the validated monochrome switch.
            payload: Payload::Variable { minimum: 128 + 2 * 8 },
            format_error: "film_grain_texture_format",
            budget_error: "film_grain_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn simple_wire_removal() -> Self {
        Self {
            label: "mondrian.simple-wire-removal",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("simple_wire_removal.wgsl")
            ),
            payload: Payload::Pair { minimum: 64 },
            format_error: "simple_wire_removal_texture_format",
            budget_error: "simple_wire_removal_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn split() -> Self {
        Self {
            label: "mondrian.split",
            shader: SPLIT_SHADER,
            // Three header records plus at least one scanline.
            payload: Payload::Variable { minimum: 128 },
            format_error: "split_texture_format",
            budget_error: "split_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn magnify() -> Self {
        Self {
            label: "mondrian.magnify",
            shader: MAGNIFY_SHADER,
            payload: Payload::OutputRaster(mondrian_effects::MagnifyGrade::gpu_upload_bytes),
            format_error: "magnify_texture_format",
            budget_error: "magnify_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn liquify() -> Self {
        Self {
            label: "mondrian.liquify",
            shader: include_str!("liquify.wgsl"),
            payload: Payload::Variable { minimum: 4 },
            format_error: "liquify_texture_format",
            budget_error: "liquify_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn directional_blur() -> Self {
        Self {
            label: "mondrian.directional-blur",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("directional_blur.wgsl")
            ),
            payload: Payload::Variable { minimum: 8 },
            format_error: "directional_blur_texture_format",
            budget_error: "directional_blur_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn radial_blur() -> Self {
        Self {
            label: "mondrian.radial-blur",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("associated_sample.wgsl"),
                "\n",
                include_str!("radial_blur.wgsl")
            ),
            payload: Payload::Variable { minimum: 48 },
            format_error: "radial_blur_texture_format",
            budget_error: "radial_blur_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn lens_distortion() -> Self {
        Self {
            label: "mondrian.lens-distortion",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("associated_sample.wgsl"),
                "\n",
                include_str!("lens_distortion.wgsl")
            ),
            payload: Payload::Variable { minimum: 48 },
            format_error: "lens_distortion_texture_format",
            budget_error: "lens_distortion_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn wave_warp() -> Self {
        Self {
            label: "mondrian.wave-warp",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("associated_sample.wgsl"),
                "\n",
                include_str!("wave_warp.wgsl")
            ),
            // Eight header words and at least one four-word sample per axis.
            payload: Payload::Variable { minimum: 64 },
            format_error: "wave_warp_texture_format",
            budget_error: "wave_warp_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn plasma() -> Self {
        Self {
            label: "mondrian.plasma",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("plasma.wgsl")
            ),
            payload: Payload::Raster(mondrian_effects::plasma::PlasmaGpuControls::gpu_upload_bytes),
            format_error: "plasma_texture_format",
            budget_error: "plasma_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn spherize() -> Self {
        Self {
            label: "mondrian.spherize",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("radial_remap.wgsl"),
                "\n",
                include_str!("spherize.wgsl")
            ),
            payload: Payload::Raster(mondrian_effects::SpherizeGrade::gpu_upload_bytes),
            format_error: "spherize_texture_format",
            budget_error: "spherize_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn polar_coordinates() -> Self {
        Self {
            label: "mondrian.polar_coordinates",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("associated_sample.wgsl"),
                "\n",
                include_str!("polar_coordinates.wgsl")
            ),
            payload: Payload::Variable { minimum: 12 },
            format_error: "polar_coordinates_texture_format",
            budget_error: "polar_coordinates_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn twirl() -> Self {
        Self {
            label: "mondrian.twirl",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("radial_remap.wgsl"),
                "\n",
                include_str!("periodic.wgsl"),
                "\n",
                include_str!("twirl.wgsl")
            ),
            payload: Payload::Raster(mondrian_effects::TwirlGrade::gpu_upload_bytes),
            format_error: "twirl_texture_format",
            budget_error: "twirl_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn mirror() -> Self {
        Self {
            label: "mondrian.mirror",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("associated_sample.wgsl"),
                "\n",
                include_str!("mirror.wgsl")
            ),
            payload: Payload::Raster(mondrian_effects::MirrorGrade::gpu_upload_bytes),
            format_error: "mirror_texture_format",
            budget_error: "mirror_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn ripple() -> Self {
        Self {
            label: "mondrian.ripple",
            shader: concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("radial_remap.wgsl"),
                "\n",
                include_str!("periodic.wgsl"),
                "\n",
                include_str!("ripple.wgsl")
            ),
            payload: Payload::Raster(mondrian_effects::RippleGrade::gpu_upload_bytes),
            format_error: "ripple_texture_format",
            budget_error: "ripple_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn prism() -> Self {
        Self {
            label: "mondrian.prism_blur",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("spatial_pass_gpu/prism.wgsl")
            ),
            payload: Payload::Variable { minimum: 16 },
            format_error: "prism_blur_texture_format",
            budget_error: "prism_blur_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn bulge() -> Self {
        Self {
            label: "mondrian.bulge",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("bulge.wgsl")
            ),
            payload: Payload::Raster(mondrian_effects::BulgeGrade::gpu_upload_bytes),
            format_error: "bulge_texture_format",
            budget_error: "bulge_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn brush_strokes() -> Self {
        Self {
            label: "mondrian.brush-strokes",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("brush_strokes.wgsl")
            ),
            payload: Payload::Fixed(mondrian_effects::BrushStrokesGrade::GPU_BYTES),
            format_error: "brush_strokes_texture_format",
            budget_error: "brush_strokes_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn scatter() -> Self {
        Self {
            label: "mondrian.scatter",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("scatter.wgsl")
            ),
            payload: Payload::Fixed(mondrian_effects::ScatterGrade::GPU_BYTES),
            format_error: "scatter_texture_format",
            budget_error: "scatter_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn lens_flare() -> Self {
        Self {
            label: "mondrian.lens_flare",
            shader: concat!(
                include_str!("raster_pattern.wgsl"),
                "\n",
                include_str!("lens_flare.wgsl")
            ),
            payload: Payload::Fixed(mondrian_effects::LensFlareGrade::GPU_BYTES),
            format_error: "lens_flare_texture_format",
            budget_error: "lens_flare_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn motion_tile() -> Self {
        Self {
            label: "mondrian.motion_tile",
            shader: include_str!("motion_tile.wgsl"),
            payload: Payload::Raster(motion_tile_bytes),
            format_error: "motion_tile_texture_format",
            budget_error: "motion_tile_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    pub(crate) fn kaleidoscope() -> Self {
        Self {
            label: "mondrian.kaleidoscope",
            shader: include_str!("kaleidoscope.wgsl"),
            payload: Payload::Raster(|_, height| {
                mondrian_effects::KaleidoscopeGrade::gpu_upload_bytes(height)
            }),
            format_error: "kaleidoscope_texture_format",
            budget_error: "kaleidoscope_device_budget",
            pipeline: OnceLock::new(),
        }
    }

    fn create_pipeline(&self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(self.label),
            source: wgpu::ShaderSource::Wgsl(self.shader.into()),
        });
        let entries = [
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
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(self.payload.min_bytes()),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ];
        let count = if matches!(self.payload, Payload::Pair { .. }) {
            3
        } else {
            2
        };
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(self.label),
            entries: &entries[..count],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(self.label),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(self.label),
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
        })
    }

    pub(crate) fn fits(bytes: u64, limits: &wgpu::Limits) -> bool {
        let max_binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        (4..=max_binding).contains(&bytes) && limits.max_storage_buffers_per_shader_stage >= 1
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        words: &[u32],
    ) -> Result<(), EffectSpatialGpuError> {
        self.record_inputs(device, encoder, (source, None), destination, words)
    }

    pub(crate) fn record_inputs(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        (source, second): (&wgpu::Texture, Option<&wgpu::Texture>),
        destination: &wgpu::Texture,
        words: &[u32],
    ) -> Result<(), EffectSpatialGpuError> {
        if second.is_some() != matches!(self.payload, Payload::Pair { .. })
            || second.is_some_and(|t| {
                t.format() != FORMAT || t.size() != source.size() || t == destination
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(self.format_error));
        }
        if source.format() != FORMAT
            || destination.format() != FORMAT
            || (!matches!(self.payload, Payload::OutputRaster(_))
                && source.size() != destination.size())
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(self.format_error));
        }
        let bytes = std::mem::size_of_val(words) as u64;
        if bytes < self.payload.min_bytes()
            || self
                .payload
                .bytes(destination.width(), destination.height())
                .is_some_and(|expected| bytes != expected)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "spatial_index_map_size",
            ));
        }
        if !Self::fits(bytes, &device.limits()) {
            return Err(EffectSpatialGpuError::UnsupportedPass(self.budget_error));
        }
        let pipeline = self.pipeline.get_or_init(|| self.create_pipeline(device));
        let storage = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(self.label),
            contents: bytemuck::cast_slice(words),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let source = source.create_view(&Default::default());
        let destination = destination.create_view(&Default::default());
        let extra = second.map(|t| t.create_view(&Default::default()));
        let entries = [
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&source),
            },
            wgpu::BindGroupEntry { binding: 1, resource: storage.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(extra.as_ref().unwrap_or(&source)),
            },
        ];
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(self.label),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries[..if extra.is_some() { 3 } else { 2 }],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(self.label),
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
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bindings, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

/// One word per column followed by one word per row.
pub(crate) fn motion_tile_bytes(width: u32, height: u32) -> u64 {
    (u64::from(width) + u64::from(height)) * 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kaleidoscope_binding_admits_a_complete_row_and_scales_with_height() {
        let layout = StorageRemap::kaleidoscope().payload;
        assert_eq!(layout.min_bytes(), 216);
        assert_eq!(layout.bytes(1, 8192), Some(216 * 8192));
        assert_eq!(layout.bytes(8192, 1), Some(216));
        assert_eq!(StorageRemap::motion_tile().payload.min_bytes(), 8);
        assert_eq!(StorageRemap::liquify().payload.min_bytes(), 4);
    }

    #[test]
    fn motion_tile_checks_both_binding_limits_and_fragment_storage_support() {
        let size = motion_tile_bytes(4096, 2160);
        assert_eq!(size, 25_024);
        let mut limits = wgpu::Limits {
            max_storage_buffer_binding_size: size,
            max_buffer_size: size,
            ..Default::default()
        };
        assert!(StorageRemap::fits(size, &limits));
        limits.max_storage_buffer_binding_size -= 1;
        assert!(!StorageRemap::fits(size, &limits));
        limits.max_storage_buffer_binding_size = size;
        limits.max_buffer_size -= 1;
        assert!(!StorageRemap::fits(size, &limits));
        limits.max_buffer_size = size;
        limits.max_storage_buffers_per_shader_stage = 0;
        assert!(!StorageRemap::fits(size, &limits));
    }
}
