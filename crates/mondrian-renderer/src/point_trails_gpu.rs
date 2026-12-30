//! Ordered point trail rendering in a single device pass.

use crate::{
    gpu_command::GpuCommandEncoder,
    multi_source_gpu::ResourcePlan,
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{point_trails::PointTrailsPacket, EffectFrameExtent, EffectGpuSpatialPass};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.point-trails";
type Controls = [[f32; 4]; 2];

fn prepare(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<(ResourcePlan, PointTrailsPacket), EffectSpatialGpuError> {
    let EffectGpuSpatialPass::PointTrails { grade, sampling } = pass else {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    };
    let packet = grade.packet(
        extent,
        sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?,
    )?;
    let marks = size_of_val(packet.marks.as_slice()) as u64;
    let tiles = size_of_val(packet.tiles.as_slice()) as u64;
    let uniform = size_of::<Controls>() as u64;
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    Ok((
        ResourcePlan {
            draws: 1,
            draw_pixels: pixels + packet.candidate_pixels,
            scratch_bytes: uniform + marks + tiles,
            private_textures: 0,
            largest_buffer: marks.max(tiles).max(uniform),
            largest_storage_binding: marks.max(tiles),
        },
        packet,
    ))
}

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    prepare(pass, extent).map(|(resources, _)| resources)
}

pub(crate) struct PointTrailsGpu(ImageStages<Controls, 1, 2>);

impl PointTrailsGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            LABEL,
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("point_trails.wgsl")
            ),
            ["paint"],
            0,
        ))
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        pass: &EffectGpuSpatialPass,
    ) -> Result<(), EffectSpatialGpuError> {
        let (width, height) = (source.width(), source.height());
        let (resources, packet) = prepare(pass, EffectFrameExtent::new(width, height))?;
        let limits = device.limits();
        if !resources.fits(&limits)
            || limits.max_storage_buffers_per_shader_stage < 2
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || limits.max_compute_workgroups_per_dimension < width.max(height).div_ceil(8)
            || source.size() != destination.size()
            || [source, destination].iter().any(|tex| {
                tex.format() != wgpu::TextureFormat::Rgba32Float
                    || tex.sample_count() != 1
                    || tex.depth_or_array_layers() != 1
                    || tex.dimension() != wgpu::TextureDimension::D2
            })
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "point_trails_resources",
            ));
        }
        let upload = |contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(LABEL),
                contents,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let marks = upload(bytemuck::cast_slice(&packet.marks));
        let masks = upload(bytemuck::cast_slice(&packet.tiles));
        let group = self.0.bind(
            device,
            &source.create_view(&wgpu::TextureViewDescriptor::default()),
            &destination.create_view(&wgpu::TextureViewDescriptor::default()),
            &packet.controls,
            &[
                wgpu::BindGroupEntry { binding: 3, resource: marks.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: masks.as_entire_binding() },
            ],
        );
        self.0.dispatch(encoder, &group, 0, width.div_ceil(8), height.div_ceil(8));
        Ok(())
    }
}
