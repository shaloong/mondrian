//! Presentation-only linear-light matting in working or display primaries.

use crate::{
    ColorFrameAlpha, ColorFrameDomain, ColorFrameEncoding, ColorFrameSpace,
    GpuColorFrameAllocationPlan, GpuColorFrameHandle, GpuColorFrameIdAllocator,
    GpuColorFrameResource, GpuColorFrameTextureFormat, GpuColorFrameWgpuResource,
    GpuColorFrameWgpuResourcePool,
};
use mondrian_core::types::ColorSpace;
use mondrian_core::{Color, ColorEngine, OcioColorSpaceIdentity, WorkingColorSpace};
use wgpu::util::DeviceExt;

/// Opaque Viewer canvas with two sRGB overlays, matching the UI paint order.
/// Geometry is expressed in canvas points, independently of Retina scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuDisplayCalibrationBackdrop {
    /// Opaque sRGB canvas color.
    pub canvas: Color,
    /// sRGB overlay covering the canvas.
    pub dark: Color,
    /// sRGB overlay covering the even checker tiles.
    pub light: Color,
    /// Logical checker tile size.
    pub tile_size: f32,
    /// Visible texture origin relative to the complete canvas, in points.
    pub offset: [f32; 2],
    /// Logical points per output texture pixel.
    pub pixel_step: [f32; 2],
}

impl GpuDisplayCalibrationBackdrop {
    /// Constant opaque background for headless presentation and validation.
    pub const fn solid(color: Color) -> Self {
        Self {
            canvas: color,
            dark: Color::TRANSPARENT,
            light: Color::TRANSPARENT,
            tile_size: 16.0,
            offset: [0.0; 2],
            pixel_step: [1.0; 2],
        }
    }

    /// Exact bit identity for a physical presentation cache entry.
    pub fn key_suffix(self) -> String {
        self.components().into_iter().map(|v| format!("{:08x}", v.to_bits())).collect()
    }

    fn components(self) -> [f32; 17] {
        [
            self.canvas.r,
            self.canvas.g,
            self.canvas.b,
            self.canvas.a,
            self.dark.r,
            self.dark.g,
            self.dark.b,
            self.dark.a,
            self.light.r,
            self.light.g,
            self.light.b,
            self.light.a,
            self.tile_size,
            self.offset[0],
            self.offset[1],
            self.pixel_step[0],
            self.pixel_step[1],
        ]
    }

    pub(crate) fn validate(self) -> Result<(), String> {
        if !self.components().into_iter().all(f32::is_finite)
            || self.canvas.a != 1.0
            || self.tile_size <= 0.0
            || self.pixel_step.into_iter().any(|v| v <= 0.0)
            || [self.canvas, self.dark, self.light]
                .into_iter()
                .any(|c| [c.r, c.g, c.b, c.a].into_iter().any(|v| !(0.0..=1.0).contains(&v)))
        {
            return Err("Viewer presentation backdrop must be finite, normalized and opaque, with positive sampling geometry".to_owned());
        }
        Ok(())
    }

    fn uniforms(self, working: WorkingColorSpace) -> Result<MatteUniforms, String> {
        self.validate()?;
        let mut colors = [
            self.canvas.r,
            self.canvas.g,
            self.canvas.b,
            self.canvas.a,
            self.dark.r,
            self.dark.g,
            self.dark.b,
            self.dark.a,
            self.light.r,
            self.light.g,
            self.light.b,
            self.light.a,
        ];
        // These are standardized sRGB UI colors, never scene content or a
        // creative view. Reuse the core's immutable OCIO identity processor.
        ColorEngine::mondrian_standard().convert_identity_float(
            &mut colors,
            OcioColorSpaceIdentity::Color(ColorSpace::Srgb),
            OcioColorSpaceIdentity::Working(working),
        )?;
        Ok(MatteUniforms {
            canvas: colors[0..4].try_into().unwrap(),
            dark: colors[4..8].try_into().unwrap(),
            light: colors[8..12].try_into().unwrap(),
            geometry: [
                self.offset[0],
                self.offset[1],
                self.pixel_step[0],
                self.pixel_step[1],
            ],
            tile_size: self.tile_size,
            source_is_associated: 0,
            padding: [0; 2],
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MatteUniforms {
    canvas: [f32; 4],
    dark: [f32; 4],
    light: [f32; 4],
    geometry: [f32; 4],
    tile_size: f32,
    source_is_associated: u32,
    padding: [u32; 2],
}

pub(crate) struct GpuDisplayMattePipeline {
    pipeline: wgpu::RenderPipeline,
    bindings: wgpu::BindGroupLayout,
    backdrop: Option<(
        (GpuDisplayCalibrationBackdrop, WorkingColorSpace),
        MatteUniforms,
    )>,
}

impl GpuDisplayMattePipeline {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mondrian.display-matte.shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mondrian.display-matte.bindings"),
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
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mondrian.display-matte.layout"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mondrian.display-matte.pipeline"),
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
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, bindings, backdrop: None }
    }

    pub(crate) fn record(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
        ids: &mut GpuColorFrameIdAllocator,
        pool: &GpuColorFrameWgpuResourcePool,
        input: &GpuColorFrameResource<GpuColorFrameWgpuResource>,
        backdrop: GpuDisplayCalibrationBackdrop,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, String> {
        let descriptor = input.handle().descriptor();
        let working = match (
            descriptor.domain,
            descriptor.color_space,
            descriptor.encoding,
        ) {
            (
                ColorFrameDomain::Display,
                ColorFrameSpace::Working(WorkingColorSpace::LinearRec709),
                ColorFrameEncoding::LinearFloat,
            ) => WorkingColorSpace::LinearRec709,
            (
                ColorFrameDomain::Working,
                ColorFrameSpace::Working(working),
                ColorFrameEncoding::LinearFloat,
            ) if descriptor.alpha.is_premultiplied() => working,
            _ => return Err(
                "Viewer matting requires display-linear Rec.709 or associated working-linear color"
                    .to_owned(),
            ),
        };
        let key = (backdrop, working);
        // Opaque black is the analysis matte in every linear working space.
        // Keep the last themed palette cached when alternating with analysis.
        let mut params = if backdrop == GpuDisplayCalibrationBackdrop::solid(Color::BLACK) {
            MatteUniforms {
                canvas: [0.0, 0.0, 0.0, 1.0],
                dark: [0.0; 4],
                light: [0.0; 4],
                geometry: [0.0, 0.0, 1.0, 1.0],
                tile_size: backdrop.tile_size,
                source_is_associated: 0,
                padding: [0; 2],
            }
        } else {
            if self.backdrop.as_ref().map(|(key, _)| *key) != Some(key) {
                self.backdrop = Some((key, backdrop.uniforms(working)?));
            }
            self.backdrop.as_ref().unwrap().1
        };
        params.source_is_associated = u32::from(descriptor.alpha.is_premultiplied());
        // Each record owns immutable parameters. Rewriting a shared buffer
        // could change a previously encoded, not-yet-completed frame.
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mondrian.display-matte.params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mondrian.display-matte.frame"),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&input.resource().texture_view),
                },
                wgpu::BindGroupEntry { binding: 1, resource: buffer.as_entire_binding() },
            ],
        });
        let handle = GpuColorFrameHandle::new(
            ids.allocate().map_err(|e| e.to_string())?,
            crate::ColorFrameDescriptor { alpha: ColorFrameAlpha::Opaque, ..descriptor },
            GpuColorFrameTextureFormat::Rgba32Float,
            "viewer-display-matte",
        )
        .map_err(|e| e.to_string())?;
        let output = pool.acquire(device, &GpuColorFrameAllocationPlan::for_handle(handle));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mondrian.display-matte.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output.resource().texture_view,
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
        pass.draw(0..4, 0..1);
        drop(pass);
        Ok(output)
    }
}

const SHADER: &str = r#"
@group(0) @binding(0) var signal: texture_2d<f32>;
struct Params {
    canvas: vec4<f32>,
    dark: vec4<f32>,
    light: vec4<f32>,
    geometry: vec4<f32>,
    tile_size: f32,
    source_is_associated: u32,
    padding: vec2<u32>,
};
@group(0) @binding(1) var<uniform> params: Params;
@vertex fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 4>(vec2(-1.0,-1.0),vec2(1.0,-1.0),vec2(-1.0,1.0),vec2(1.0,1.0));
    return vec4(positions[index], 0.0, 1.0);
}
@fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let point = params.geometry.xy + position.xy * params.geometry.zw;
    let cell = vec2<i32>(floor(point / params.tile_size));
    var background = mix(params.canvas.rgb, params.dark.rgb, params.dark.a);
    if ((cell.x + cell.y) % 2 == 0) { background = mix(background, params.light.rgb, params.light.a); }
    let source = textureLoad(signal, vec2<i32>(floor(position.xy)), 0);
    if (params.source_is_associated != 0u) {
        return vec4(fma(background, vec3(1.0 - source.a), source.rgb), 1.0);
    }
    let alpha = clamp(source.a, 0.0, 1.0);
    if (!(alpha > 0.0)) { return vec4(background, 1.0); }
    return vec4(mix(background, source.rgb, alpha), 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn display_linear_matte_retains_associated_light_over_the_actual_checker() {
        let Ok(context) = crate::GpuContext::new().await else {
            return;
        };
        mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
        let mut matte = GpuDisplayMattePipeline::new(&context.device);
        let pool = GpuColorFrameWgpuResourcePool::default();
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        let backdrop = GpuDisplayCalibrationBackdrop {
            light: Color::WHITE,
            tile_size: 1.0,
            ..GpuDisplayCalibrationBackdrop::solid(Color::BLACK)
        };
        for (alpha, samples, expected) in [
            (
                ColorFrameAlpha::PremultipliedFloat,
                [
                    [4.0_f32, -2.0, 0.125, 0.0],
                    [1.0, 2.0, 3.0, 0.0],
                    [0.5, -0.5, 0.125, -0.5],
                ],
                [
                    [5.0, -1.0, 1.125, 1.0],
                    [1.0, 2.0, 3.0, 1.0],
                    [2.0, 1.0, 1.625, 1.0],
                ],
            ),
            (
                ColorFrameAlpha::StraightCoverage,
                [
                    [4.0, -2.0, 0.125, 0.0],
                    [1.0, 2.0, 3.0, 0.5],
                    [0.5, -0.5, 0.125, 1.0],
                ],
                [
                    [1.0, 1.0, 1.0, 1.0],
                    [0.5, 1.0, 1.5, 1.0],
                    [0.5, -0.5, 0.125, 1.0],
                ],
            ),
        ] {
            let extent = wgpu::Extent3d {
                width: samples.len() as u32,
                height: 1,
                depth_or_array_layers: 1,
            };
            let desc = crate::ColorFrameDescriptor {
                width: extent.width,
                height: extent.height,
                domain: ColorFrameDomain::Display,
                color_space: WorkingColorSpace::LinearRec709.into(),
                encoding: ColorFrameEncoding::LinearFloat,
                residency: crate::ColorFrameResidency::Gpu,
                alpha,
            };
            let input_handle = GpuColorFrameHandle::new(
                ids.allocate().unwrap(),
                desc,
                GpuColorFrameTextureFormat::Rgba32Float,
                "viewer-matte-test-input",
            )
            .unwrap();
            let input = pool.acquire(
                &context.device,
                &GpuColorFrameAllocationPlan::for_handle(input_handle),
            );
            context.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &input.resource().texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&samples),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(extent.width * 16),
                    rows_per_image: Some(extent.height),
                },
                extent,
            );
            let mut encoder = context.device.create_command_encoder(&Default::default());
            let output = matte
                .record(
                    &context.device,
                    &mut encoder,
                    &mut ids,
                    &pool,
                    &input,
                    backdrop,
                )
                .unwrap();
            assert_eq!(
                output.handle().descriptor(),
                crate::ColorFrameDescriptor { alpha: ColorFrameAlpha::Opaque, ..desc }
            );
            let plan =
                crate::GpuColorFrameReadbackPlan::encoded_rgba32float(output.handle().clone())
                    .unwrap();
            let readback = crate::GpuColorFrameReadback::record_copy(
                &context.device,
                &mut encoder,
                &plan,
                &output,
            )
            .unwrap();
            let submission = context.queue.submit(std::iter::once(encoder.finish()));
            let slice = readback.slice(..);
            let (sender, receiver) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).unwrap();
            });
            context
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(std::time::Duration::from_secs(10)),
                })
                .unwrap();
            receiver.recv_timeout(std::time::Duration::from_secs(2)).unwrap().unwrap();
            let actual =
                plan.unpack_mapped_rgba32float(&slice.get_mapped_range().unwrap()).unwrap();
            readback.unmap();
            assert_eq!(actual.len(), expected.as_flattened().len());
            for (value, reference) in actual.into_iter().zip(expected.as_flattened()) {
                assert!(
                    (value - reference).abs() <= 2.0e-6,
                    "{alpha:?}: {value} != {reference}"
                );
            }
        }
    }

    #[test]
    fn rejects_nonfinite_transparent_or_invalid_sampling_backdrops() {
        let valid = GpuDisplayCalibrationBackdrop::solid(Color::BLACK);
        assert!(valid.validate().is_ok());
        for invalid in [
            GpuDisplayCalibrationBackdrop { canvas: Color::TRANSPARENT, ..valid },
            GpuDisplayCalibrationBackdrop { offset: [f32::NAN, 0.0], ..valid },
            GpuDisplayCalibrationBackdrop { pixel_step: [1.0, 0.0], ..valid },
            GpuDisplayCalibrationBackdrop { tile_size: -1.0, ..valid },
            GpuDisplayCalibrationBackdrop {
                dark: Color { r: f32::INFINITY, ..Color::BLACK },
                ..valid
            },
        ] {
            assert!(invalid.validate().is_err(), "{invalid:?}");
        }
    }
}
