//! One-pass compositing. The raw Z plane is never used as the gradient.
use crate::{
    data_plane_gpu::valid_grids,
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_driver::GPU_SPATIAL_MAX_RASTER_DIMENSION,
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, IDENTITY_AFFINE};
type Controls = [[f32; 4]; 4];

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let EffectGpuSpatialPass::Fog3D { slots, .. } = pass else {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    };
    if !matches!(slots.as_ref(), [Some(_), _]) {
        return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
    }
    let (w, h) = (extent.width(), extent.height());
    if extent.is_empty() || w.max(h) > GPU_SPATIAL_MAX_RASTER_DIMENSION {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    }
    let bytes = size_of::<Controls>() as u64;
    Ok(ResourcePlan {
        draws: 1,
        draw_pixels: u64::from(w) * u64::from(h),
        scratch_bytes: bytes,
        private_textures: 0,
        largest_buffer: bytes,
        largest_storage_binding: 0,
    })
}

pub(crate) struct Fog3DGpu(ImageStages<Controls, 1>);

impl Fog3DGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            "mondrian.fog_3d",
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("depth_range.wgsl"),
                "\n",
                include_str!("spatial_pass_gpu/associated_plane.wgsl"),
                "\n",
                include_str!("fog3d.wgsl")
            ),
            ["fog3d"],
            2,
        ))
    }

    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), EffectSpatialGpuError> {
        let EffectGpuSpatialPass::Fog3D { grade, .. } = job.pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(job.pass.name()));
        };
        let [Some(depth), layer] = job.sources else {
            return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
        };
        let (w, h) = (job.primary.width(), job.primary.height());
        let resources = plan(job.pass, EffectFrameExtent::new(w, h))?;
        let limits = job.device.limits();
        if depth.transform != IDENTITY_AFFINE
            || !valid_grids(job.primary, depth.texture, job.output)
            || layer.is_some_and(|g| !valid_grids(job.primary, g.texture, job.output))
            || !resources.fits(&limits)
            || limits.max_sampled_textures_per_shader_stage < 3
            || limits.max_uniform_buffer_binding_size < resources.largest_buffer
            || limits.max_compute_workgroups_per_dimension < w.max(h).div_ceil(8)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(job.pass.name()));
        }
        let controls = grade.gpu_controls(layer.map(|g| g.transform))?;
        // A disabled gradient aliases the primary read-only view. Its uniform
        // flag prevents the shader from observing any substitute values.
        let primary = job.primary.create_view(&Default::default());
        let gradient = layer.map(|g| g.texture.create_view(&Default::default()));
        let depth = depth.texture.create_view(&Default::default());
        let group = self.0.bind(
            job.device,
            &primary,
            &job.output.create_view(&Default::default()),
            &controls,
            &[
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&depth),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(
                        gradient.as_ref().unwrap_or(&primary),
                    ),
                },
            ],
        );
        self.0.dispatch(job.encoder, &group, 0, w.div_ceil(8), h.div_ceil(8));
        Ok(())
    }
}
