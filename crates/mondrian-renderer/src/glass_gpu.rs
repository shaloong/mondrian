//! GPU height pyramid and lighting draw on a layer's own raster.

use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::{
    AuxiliaryCoordinateMapping, AuxiliaryFilter, AuxiliaryOutOfBounds, AuxiliarySampling,
    EffectFrameExtent, EffectGpuSpatialPass, EffectRasterBounds, GlassGpuControls, GlassHeightPlan,
};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.glass";
#[derive(Clone, Copy)]
enum FieldFormat {
    Scalar,
    Chroma,
}

impl FieldFormat {
    fn for_vector(grade: mondrian_effects::VectorBlurGrade) -> Self {
        if grade.uses_chroma_field() {
            Self::Chroma
        } else {
            Self::Scalar
        }
    }

    fn texture(self) -> wgpu::TextureFormat {
        match self {
            Self::Scalar => wgpu::TextureFormat::R32Float,
            Self::Chroma => wgpu::TextureFormat::Rg32Float,
        }
    }

    fn bytes(self) -> u64 {
        match self {
            Self::Scalar => 4,
            Self::Chroma => 8,
        }
    }
}
const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const CONTROL_BYTES: u64 = 176;

pub(crate) struct GlassGpuPlan {
    extent: EffectFrameExtent,
    controls: GlassGpuControls,
    pub(crate) draws: u32,
    pub(crate) draw_pixels: u64,
    pub(crate) working_bytes: u64,
    pub(crate) scratch_bytes: u64,
    light_bytes: u64,
}

impl GlassGpuPlan {
    pub(crate) fn new(
        pass: &EffectGpuSpatialPass,
        primary: EffectFrameExtent,
        stage: EffectRasterBounds,
    ) -> Result<Self, EffectSpatialGpuError> {
        let EffectGpuSpatialPass::Glass { grade, lighting, projection, sampling, .. } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let controls =
            grade.gpu_controls(sampling, primary, stage, lighting.as_deref(), *projection)?;
        let extent = stage.extent();
        let light_bytes = light_buffer_bytes(controls.packed_lights().len());
        let (draws, draw_pixels, working_bytes, scratch_bytes) = field_chain_cost(
            controls.height_plan(),
            extent,
            light_bytes,
            FieldFormat::Scalar,
        );
        Ok(Self {
            extent,
            controls,
            draws,
            draw_pixels,
            working_bytes,
            scratch_bytes,
            light_bytes,
        })
    }

    pub(crate) fn fits(&self, limits: &wgpu::Limits) -> bool {
        self.light_bytes <= limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
            && CONTROL_BYTES <= limits.max_uniform_buffer_binding_size
            && self.extent.width() <= limits.max_texture_dimension_2d
            && self.extent.height() <= limits.max_texture_dimension_2d
    }

    /// Before source sampling is available, bound all retained scalar layouts.
    pub(crate) fn recording_bound(extent: EffectFrameExtent, light_count: usize) -> (u64, u64) {
        field_recording_bound(extent, light_count, FieldFormat::Scalar)
    }
}

fn field_recording_bound(
    extent: EffectFrameExtent,
    light_count: usize,
    format: FieldFormat,
) -> (u64, u64) {
    let mut size = [extent.width(), extent.height()];
    let area = |[w, h]: [u32; 2]| u64::from(w) * u64::from(h);
    let mut height_pixels = area(size);
    let mut peak = height_pixels.saturating_mul(3);
    for _ in 3..GlassHeightPlan::MAX_PLANES {
        size = size.map(|axis| axis.div_ceil(2));
        let reduced = area(size);
        height_pixels = height_pixels.saturating_add(reduced);
        peak = peak.max(height_pixels.saturating_add(reduced.saturating_mul(2)));
    }
    let planes = u64::from(GlassHeightPlan::MAX_PLANES);
    let bytes = peak
        .saturating_mul(format.bytes())
        .saturating_add(CONTROL_BYTES * (planes + 1))
        .saturating_add(light_buffer_bytes(light_count));
    (bytes, planes)
}

fn light_buffer_bytes(count: usize) -> u64 {
    (count.max(1) as u64).saturating_mul(64)
}

fn field_chain_cost(
    height: GlassHeightPlan,
    extent: EffectFrameExtent,
    storage_bytes: u64,
    format: FieldFormat,
) -> (u32, u64, u64, u64) {
    let area = |width, height| u64::from(width) * u64::from(height);
    let mut size = [extent.width(), extent.height()];
    let pixels = area(size[0], size[1]);
    let mut draw_pixels = pixels.saturating_mul(2);
    let mut height_pixels = pixels;
    let mut draws = 2;
    let mut factor = 1;
    while factor < height.factor {
        size = size.map(|axis| axis.div_ceil(2));
        let pixels = area(size[0], size[1]);
        height_pixels = height_pixels.saturating_add(pixels);
        draw_pixels = draw_pixels.saturating_add(pixels);
        draws += 1;
        factor *= 2;
    }
    for radius in height.radius {
        if radius > 0.0 {
            let pixels = area(size[0], size[1]);
            height_pixels = height_pixels.saturating_add(pixels);
            draw_pixels = draw_pixels.saturating_add(pixels);
            draws += 1;
        }
    }
    let scratch_bytes = height_pixels
        .saturating_mul(format.bytes())
        .saturating_add(CONTROL_BYTES * u64::from(draws))
        .saturating_add(storage_bytes);
    let working_bytes = pixels.saturating_mul(32).saturating_add(scratch_bytes);
    (draws, draw_pixels, working_bytes, scratch_bytes)
}

pub(crate) struct VectorBlurGpuPlan {
    extent: EffectFrameExtent,
    format: FieldFormat,
    height: GlassHeightPlan,
    words: [[f32; 4]; 8],
    pub(crate) draws: u32,
    pub(crate) draw_pixels: u64,
    pub(crate) working_bytes: u64,
    pub(crate) scratch_bytes: u64,
}

impl VectorBlurGpuPlan {
    pub(crate) fn recording_bound(
        extent: EffectFrameExtent,
        grade: mondrian_effects::VectorBlurGrade,
    ) -> (u64, u64) {
        field_recording_bound(extent, 0, FieldFormat::for_vector(grade))
    }

    pub(crate) fn new(
        pass: &EffectGpuSpatialPass,
        primary: EffectFrameExtent,
        stage: EffectRasterBounds,
    ) -> Result<Self, EffectSpatialGpuError> {
        let EffectGpuSpatialPass::VectorBlur { grade, sampling, .. } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let extent = stage.extent();
        if extent.is_empty() || primary.is_empty() {
            return Err(EffectSpatialGpuError::EmptyFrame);
        }
        let controls = grade.gpu_controls(sampling, extent);
        let height = controls.height;
        let words = grade.uniform_words(controls, primary, stage);
        let format = FieldFormat::for_vector(*grade);
        let (draws, draw_pixels, working_bytes, scratch_bytes) =
            field_chain_cost(height, extent, light_buffer_bytes(0), format);
        Ok(Self {
            extent,
            format,
            height,
            words,
            draws,
            draw_pixels,
            working_bytes,
            scratch_bytes,
        })
    }

    pub(crate) fn fits(&self, limits: &wgpu::Limits) -> bool {
        CONTROL_BYTES <= limits.max_uniform_buffer_binding_size
            && self.extent.width() <= limits.max_texture_dimension_2d
            && self.extent.height() <= limits.max_texture_dimension_2d
    }
}

struct HeightChainDraw<'a> {
    source: &'a wgpu::Texture,
    destination: &'a wgpu::Texture,
    auxiliary: Option<(&'a wgpu::Texture, [f32; 6], AuxiliarySampling)>,
    height: GlassHeightPlan,
    words: &'a [[f32; 4]; 8],
    lights: &'a [[f32; 16]],
    height_pipeline: &'a wgpu::RenderPipeline,
    filter: &'a FieldFilter,
    output_pipeline: &'a wgpu::RenderPipeline,
}

struct FieldFilter {
    format: FieldFormat,
    reduce: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
}

pub(crate) struct GlassGpu {
    bindings: wgpu::BindGroupLayout,
    height: wgpu::RenderPipeline,
    scalar: FieldFilter,
    chroma: FieldFilter,
    shade: wgpu::RenderPipeline,
    vector_blur_height: wgpu::RenderPipeline,
    vector_blur_chroma: wgpu::RenderPipeline,
    vector_blur: wgpu::RenderPipeline,
}

impl GlassGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let taps = mondrian_effects::BILINEAR_TAPS
            .map(|[x, y]| format!("vec2<i32>({x}, {y})"))
            .join(", ");
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(LABEL),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "const PIXEL_CENTRE: f32 = {:?};\n\
                 const GLASS_FINITE_MAX: f32 = {:e};\n\
                 const GLASS_MIN_POSITIVE: f32 = {:e};\n\
                 const BILINEAR_TAPS = array<vec2<i32>, 4>({taps});\n{}\n{}\n{}",
                    mondrian_effects::PIXEL_CENTRE,
                    f64::from(f32::MAX),
                    f64::from(f32::MIN_POSITIVE),
                    include_str!("glass.wgsl"),
                    include_str!("channel_combiner.wgsl"),
                    include_str!("vector_blur.wgsl"),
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
        let buffer = |binding, ty, minimum| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(minimum),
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
                buffer(4, wgpu::BufferBindingType::Storage { read_only: true }, 64),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(LABEL),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = |entry, format| {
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
                    entry_point: Some(entry),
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
            })
        };
        let scalar = FieldFilter {
            format: FieldFormat::Scalar,
            reduce: pipeline("fs_reduce", FieldFormat::Scalar.texture()),
            blur: pipeline("fs_blur", FieldFormat::Scalar.texture()),
        };
        let chroma = FieldFilter {
            format: FieldFormat::Chroma,
            reduce: pipeline("fs_reduce_chroma", FieldFormat::Chroma.texture()),
            blur: pipeline("fs_blur_chroma", FieldFormat::Chroma.texture()),
        };
        let height = pipeline("fs_height", scalar.format.texture());
        let shade = pipeline("fs_glass", OUTPUT_FORMAT);
        let vector_blur_height = pipeline("fs_vector_blur_height", scalar.format.texture());
        let vector_blur_chroma = pipeline("fs_vector_blur_chroma", chroma.format.texture());
        let vector_blur = pipeline("fs_vector_blur", OUTPUT_FORMAT);
        Self {
            bindings,
            height,
            scalar,
            chroma,
            shade,
            vector_blur_height,
            vector_blur_chroma,
            vector_blur,
        }
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        auxiliary: Option<(&wgpu::Texture, [f32; 6], AuxiliarySampling)>,
        plan: &GlassGpuPlan,
    ) -> Result<(), EffectSpatialGpuError> {
        let valid_picture = |texture: &wgpu::Texture| texture.format() == OUTPUT_FORMAT;
        let expected = (plan.extent.width(), plan.extent.height());
        if !plan.fits(&device.limits())
            || plan.working_bytes > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || [source, destination].into_iter().any(|texture| {
                !valid_picture(texture) || (texture.width(), texture.height()) != expected
            })
            || auxiliary.is_some_and(|(map, transform, _)| {
                !valid_picture(map) || !transform.into_iter().all(f32::is_finite)
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass("glass_working_set"));
        }
        self.record_height_chain(
            device,
            encoder,
            HeightChainDraw {
                source,
                destination,
                auxiliary,
                height: plan.controls.height_plan(),
                words: plan.controls.uniform_words(),
                lights: plan.controls.packed_lights(),
                height_pipeline: &self.height,
                filter: &self.scalar,
                output_pipeline: &self.shade,
            },
        );
        Ok(())
    }

    pub(crate) fn record_vector_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        auxiliary: Option<(&wgpu::Texture, [f32; 6], AuxiliarySampling)>,
        plan: &VectorBlurGpuPlan,
    ) -> Result<(), EffectSpatialGpuError> {
        let expected = (plan.extent.width(), plan.extent.height());
        if !plan.fits(&device.limits())
            || plan.working_bytes > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || [source, destination].into_iter().any(|texture| {
                texture.format() != OUTPUT_FORMAT || (texture.width(), texture.height()) != expected
            })
            || auxiliary.is_some_and(|(map, transform, _)| {
                map.format() != OUTPUT_FORMAT || !transform.into_iter().all(f32::is_finite)
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "vector_blur_working_set",
            ));
        }
        let (height_pipeline, filter) = match plan.format {
            FieldFormat::Scalar => (&self.vector_blur_height, &self.scalar),
            FieldFormat::Chroma => (&self.vector_blur_chroma, &self.chroma),
        };
        self.record_height_chain(
            device,
            encoder,
            HeightChainDraw {
                source,
                destination,
                auxiliary,
                height: plan.height,
                words: &plan.words,
                lights: &[],
                height_pipeline,
                filter,
                output_pipeline: &self.vector_blur,
            },
        );
        Ok(())
    }

    fn record_height_chain(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        draw: HeightChainDraw<'_>,
    ) {
        let HeightChainDraw {
            source,
            destination,
            auxiliary,
            height,
            words,
            lights,
            height_pipeline,
            filter,
            output_pipeline,
        } = draw;
        let expected = (source.width(), source.height());
        let light_count = lights.len();
        let dummy = [[0.0_f32; 16]];
        let light_contents = if lights.is_empty() {
            dummy.as_slice()
        } else {
            lights
        };
        let lights = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(light_contents),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let (map, [a, b, tx, c, d, ty], sampling) = auxiliary.unwrap_or((
            source,
            mondrian_effects::IDENTITY_AFFINE,
            AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP,
        ));
        let mapping = if auxiliary.is_some() {
            if sampling.mapping == AuxiliaryCoordinateMapping::FrameTransform {
                2.0
            } else {
                1.0
            }
        } else {
            0.0
        };
        let mut payload = [[0.0; 4]; 11];
        payload[..8].copy_from_slice(words);
        payload[8] = [a, b, tx, mapping];
        payload[9] = [
            c,
            d,
            ty,
            f32::from(sampling.out_of_bounds == AuxiliaryOutOfBounds::Transparent),
        ];
        payload[10] = [
            0.0,
            0.0,
            f32::from(sampling.filter == AuxiliaryFilter::Linear),
            light_count as f32,
        ];

        let source = source.create_view(&wgpu::TextureViewDescriptor::default());
        let map = map.create_view(&wgpu::TextureViewDescriptor::default());
        let draw = |encoder: &mut dyn GpuCommandEncoder,
                    pipeline,
                    plane: &wgpu::TextureView,
                    target: &wgpu::Texture,
                    payload: &[[f32; 4]; 11]| {
            let output = target.create_view(&wgpu::TextureViewDescriptor::default());
            self.draw(
                device,
                encoder,
                pipeline,
                [&source, plane, &map, &output],
                &lights,
                payload,
            );
        };
        let mut size = [expected.0, expected.1];
        let mut plane = height_plane(device, size, filter.format);
        draw(encoder, height_pipeline, &source, &plane, &payload);
        let mut factor = 1;
        while factor < height.factor {
            size = size.map(|axis| axis.div_ceil(2));
            let next = height_plane(device, size, filter.format);
            draw(
                encoder,
                &filter.reduce,
                &plane.create_view(&wgpu::TextureViewDescriptor::default()),
                &next,
                &payload,
            );
            plane = next;
            factor *= 2;
        }
        for (axis, radius) in height.radius.into_iter().enumerate() {
            if radius > 0.0 {
                let next = height_plane(device, size, filter.format);
                payload[10][0] = radius;
                payload[10][1] = axis as f32;
                draw(
                    encoder,
                    &filter.blur,
                    &plane.create_view(&wgpu::TextureViewDescriptor::default()),
                    &next,
                    &payload,
                );
                plane = next;
            }
        }
        draw(
            encoder,
            output_pipeline,
            &plane.create_view(&wgpu::TextureViewDescriptor::default()),
            destination,
            &payload,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        [original, plane, map, destination]: [&wgpu::TextureView; 4],
        lights: &wgpu::Buffer,
        payload: &[[f32; 4]; 11],
    ) {
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(payload),
            usage: wgpu::BufferUsages::UNIFORM,
        });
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
                    resource: wgpu::BindingResource::TextureView(plane),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(map),
                },
                wgpu::BindGroupEntry { binding: 3, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: lights.as_entire_binding() },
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

fn height_plane(
    device: &wgpu::Device,
    [width, height]: [u32; 2],
    field: FieldFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(LABEL),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: field.texture(),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::ImageSampling;
    use mondrian_effects::{VectorBlurGrade, VectorBlurProperty, VectorBlurType};

    #[test]
    fn vector_blur_scratch_charges_two_components_only_for_hue() {
        let extent = EffectFrameExtent::new(4096, 2160);
        let area = 4096 * 2160_u64;
        for (property, bytes) in [(VectorBlurProperty::Red, 4), (VectorBlurProperty::Hue, 8)] {
            for softness in [0.0, 2.0, 15.0, 500.0] {
                let grade = VectorBlurGrade::new(
                    VectorBlurType::Natural,
                    12.0,
                    0.0,
                    1.0,
                    property,
                    softness,
                    [0.3, 0.6, 0.1],
                )
                .unwrap();
                let pass = EffectGpuSpatialPass::VectorBlur {
                    grade,
                    sampling: Some(ImageSampling::UNIT_SQUARE),
                    external_slot: None,
                    auxiliary: None,
                };
                let stage = EffectRasterBounds::centered_on(extent, extent).unwrap();
                let plan = VectorBlurGpuPlan::new(&pass, extent, stage).unwrap();
                let (bound, planes) = VectorBlurGpuPlan::recording_bound(extent, grade);
                assert!(plan.scratch_bytes <= bound);
                assert!(u64::from(plan.draws - 1) <= planes);
                let payload = CONTROL_BYTES * u64::from(plan.draws) + 64;
                assert_eq!(
                    plan.scratch_bytes,
                    (plan.draw_pixels - area) * bytes + payload
                );
                if softness <= 2.0 {
                    let count = if softness == 0.0 { 1 } else { 3 };
                    assert_eq!(plan.scratch_bytes, area * count * bytes + payload);
                }
                assert_eq!(plan.working_bytes, area * 32 + plan.scratch_bytes);
                assert!(
                    plan.working_bytes <= crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
                );
            }
        }
    }
}
