//! A single inverse lookup into the current raster and its registered
//! history. History lifetime, upload costs and identity belong to the host.
use crate::{
    data_plane_gpu::valid_grids,
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_driver::GPU_SPATIAL_MAX_RASTER_DIMENSION,
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass};

type Controls = [[f32; 4]; 19];

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let EffectGpuSpatialPass::StabilizationReprojection { grade, slots } = pass else {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    };
    let (w, h) = (extent.width(), extent.height());
    if slots.len() != 1
        || grade.history_offset().is_some() != slots[0].is_some()
        || extent.is_empty()
        || w.max(h) > GPU_SPATIAL_MAX_RASTER_DIMENSION
    {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    }
    let controls = size_of::<Controls>() as u64;
    Ok(ResourcePlan {
        draws: 1,
        draw_pixels: u64::from(w) * u64::from(h),
        scratch_bytes: controls,
        private_textures: 0,
        largest_buffer: controls,
        largest_storage_binding: 0,
    })
}

pub(crate) struct Reproject(ImageStages<Controls, 1>);

impl Reproject {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            "mondrian.stabilization_reprojection",
            include_str!("stabilization.wgsl"),
            ["stabilize"],
            1,
        ))
    }

    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::StabilizationReprojection { grade, .. } = job.pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(job.pass.name()));
        };
        let [history] = job.sources else {
            return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
        };
        if history.is_some() != grade.history_offset().is_some() {
            return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
        }
        let (w, h) = (job.primary.width(), job.primary.height());
        let resources = plan(job.pass, EffectFrameExtent::new(w, h))?;
        let limits = job.device.limits();
        let image = history.map_or(job.primary, |raster| raster.texture);
        if !valid_grids(job.primary, image, job.output)
            || !resources.fits(&limits)
            || limits.max_sampled_textures_per_shader_stage < 2
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || limits.max_compute_workgroups_per_dimension < w.max(h).div_ceil(8)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(job.pass.name()));
        }
        let mut controls: Controls = [[0.; 4]; 19];
        controls[..17].copy_from_slice(&grade.gpu_controls());
        if let Some(history) = history {
            let [a, b, x, c, d, y] = history.transform;
            controls[17] = [a, b, x, 0.];
            controls[18] = [c, d, y, 0.];
        }
        let group = self.0.bind(
            job.device,
            &job.primary.create_view(&Default::default()),
            &job.output.create_view(&Default::default()),
            &controls,
            &[wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(
                    &image.create_view(&Default::default()),
                ),
            }],
        );
        self.0.dispatch(job.encoder, &group, 0, w.div_ceil(8), h.div_ceil(8));
        Ok(())
    }
}
