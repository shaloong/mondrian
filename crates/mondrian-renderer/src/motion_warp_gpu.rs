//! Direct motion resampling. Upload only the immutable map, never pixels.
use crate::{
    gpu_command::GpuCommandEncoder,
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{EffectFrameExtent, MotionWarpGrade};
use wgpu::util::DeviceExt as _;

const LABEL: &str = "mondrian.motion-warp";
type Controls = [[f32; 4]; 3];

pub(crate) struct MotionWarpGpu(ImageStages<Controls, 1, 1>);

impl MotionWarpGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            LABEL,
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("motion_sphere.wgsl"),
                "\n",
                include_str!("motion_warp.wgsl")
            ),
            ["resample"],
            0,
        ))
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        grade: &MotionWarpGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        let (w, h) = (source.width(), source.height());
        let limits = device.limits();
        let bytes = size_of_val(grade.gpu_points()) as u64;
        if bytes > limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
            || limits.max_storage_buffers_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || limits.max_compute_workgroups_per_dimension < w.max(h).div_ceil(8)
            || source == destination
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
                "motion_warp_resources",
            ));
        }
        let map = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(grade.gpu_points()),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let group = self.0.bind(
            device,
            &source.create_view(&wgpu::TextureViewDescriptor::default()),
            &destination.create_view(&wgpu::TextureViewDescriptor::default()),
            &grade.gpu_controls(EffectFrameExtent::new(w, h)),
            &[wgpu::BindGroupEntry { binding: 3, resource: map.as_entire_binding() }],
        );
        self.0.dispatch(encoder, &group, 0, w.div_ceil(8), h.div_ceil(8));
        Ok(())
    }
}
