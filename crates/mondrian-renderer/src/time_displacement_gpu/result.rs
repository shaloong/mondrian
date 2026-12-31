//! Publish an authenticated sparse result into the normal spatial chain.
//! This pass is separate from scatter so temporal and static consumers
//! share the same explicit, full-resolution auxiliary evidence.
use crate::{
    data_plane_gpu::valid_grids,
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_driver::GPU_SPATIAL_MAX_RASTER_DIMENSION,
    spatial_pass_gpu::{EffectSpatialGpuError as Error, ImageStages},
};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, IDENTITY_AFFINE};

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, Error> {
    let EffectGpuSpatialPass::TimeDisplacement { slots, .. } = pass else {
        return Err(Error::UnsupportedPass(pass.name()));
    };
    if !matches!(slots.as_ref(),[Some(a),Some(b)] if a!=b) {
        return Err(Error::MissingAuxiliaryInput);
    }
    let (w, h) = (extent.width(), extent.height());
    if extent.is_empty() || w.max(h) > GPU_SPATIAL_MAX_RASTER_DIMENSION {
        return Err(Error::UnsupportedPass(pass.name()));
    }
    Ok(ResourcePlan {
        draws: 1,
        draw_pixels: u64::from(w) * u64::from(h),
        scratch_bytes: super::UNIFORM_BYTES,
        private_textures: 0,
        largest_buffer: super::UNIFORM_BYTES,
        largest_storage_binding: 0,
    })
}

pub(crate) struct Publish(ImageStages<[u32; 4], 1>);

impl Publish {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            "mondrian.time_displacement.publish",
            include_str!("publish.wgsl"),
            ["publish"],
            0,
        ))
    }
    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), Error> {
        let EffectGpuSpatialPass::TimeDisplacement { sampling: Some(sampling), .. } = job.pass
        else {
            return Err(Error::UnsupportedPass(job.pass.name()));
        };
        let [Some(map), Some(result)] = job.sources else {
            return Err(Error::MissingAuxiliaryInput);
        };
        let (width, height) = (job.primary.width(), job.primary.height());
        let resources = plan(job.pass, EffectFrameExtent::new(width, height))?;
        let limits = job.device.limits();
        if result.transform != IDENTITY_AFFINE
            || result.sampling != *sampling
            || result.texture.size() != job.output.size()
            || !valid_grids(job.primary, result.texture, job.output)
            || !valid_grids(job.primary, map.texture, job.output)
            || !resources.fits(&limits)
            || limits.max_uniform_buffer_binding_size < resources.largest_buffer
            || limits.max_compute_workgroups_per_dimension < width.max(height).div_ceil(8)
        {
            return Err(Error::UnsupportedPass(job.pass.name()));
        }
        let group = self.0.bind(
            job.device,
            &result.texture.create_view(&Default::default()),
            &job.output.create_view(&Default::default()),
            &[width, height, 0, 0],
            &[],
        );
        self.0.dispatch(
            job.encoder,
            &group,
            0,
            width.div_ceil(8),
            height.div_ceil(8),
        );
        Ok(())
    }
}
