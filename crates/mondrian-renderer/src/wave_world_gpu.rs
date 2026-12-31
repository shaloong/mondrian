//! One draw from immutable grid heights and an optional live terrain.
use crate::{
    data_plane_gpu::valid_grids,
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_driver::GPU_SPATIAL_MAX_RASTER_DIMENSION,
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass};
use wgpu::util::DeviceExt;

type Controls = [[f32; 4]; 6];

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let EffectGpuSpatialPass::WaveWorld { grade, slots } = pass else {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    };
    let (w, h) = (extent.width(), extent.height());
    if slots.len() != 1 || extent.is_empty() || w.max(h) > GPU_SPATIAL_MAX_RASTER_DIMENSION {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    }
    let field = size_of_val(grade.heights()) as u64;
    let controls = size_of::<Controls>() as u64;
    Ok(ResourcePlan {
        draws: 1,
        draw_pixels: u64::from(w) * u64::from(h),
        scratch_bytes: field + controls,
        private_textures: 0,
        largest_buffer: field.max(controls),
        largest_storage_binding: field,
    })
}

pub(crate) struct WaveWorldGpu(ImageStages<Controls, 1, 1>);
impl WaveWorldGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            "mondrian.wave_world",
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("spatial_pass_gpu/associated_plane.wgsl"),
                "\n",
                include_str!("wave_world.wgsl")
            ),
            ["wave_world"],
            1,
        ))
    }

    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::WaveWorld { grade, .. } = job.pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(job.pass.name()));
        };
        let [ground] = job.sources else {
            return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
        };
        let (w, h) = (job.primary.width(), job.primary.height());
        let resources = plan(job.pass, EffectFrameExtent::new(w, h))?;
        let limits = job.device.limits();
        let image = ground.map_or(job.primary, |g| g.texture);
        if !valid_grids(job.primary, image, job.output)
            || !resources.fits(&limits)
            || limits.max_sampled_textures_per_shader_stage < 2
            || limits.max_storage_buffers_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || limits.max_compute_workgroups_per_dimension < w.max(h).div_ceil(8)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(job.pass.name()));
        }
        let controls = grade.gpu_controls(ground.map(|g| g.transform))?;
        let field = job.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wave_world.surface"),
            contents: bytemuck::cast_slice(grade.heights()),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let group = self.0.bind(
            job.device,
            &job.primary.create_view(&Default::default()),
            &job.output.create_view(&Default::default()),
            &controls,
            &[
                wgpu::BindGroupEntry { binding: 3, resource: field.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(
                        &image.create_view(&Default::default()),
                    ),
                },
            ],
        );
        self.0.dispatch(job.encoder, &group, 0, w.div_ceil(8), h.div_ceil(8));
        Ok(())
    }
}
