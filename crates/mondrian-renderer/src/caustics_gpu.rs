//! Device-resident water optics. Two integer planes suffice: once the
//! vertical filter consumes the horizontal plane, it becomes a flux map.
use crate::multi_source_gpu::{MultiSourceJob, ResourcePlan, SourceRaster};
use crate::spatial_pass_gpu::{EffectSpatialGpuError, ImageStages};
use mondrian_effects::{
    caustics::CausticsRaster, CausticsError, EffectFrameExtent, EffectGpuSpatialPass,
};

const LABEL: &str = "mondrian.caustics";
type Cells = [[f32; 4]; 24];
const UNIFORM_BYTES: u64 = size_of::<Cells>() as u64;

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let EffectGpuSpatialPass::Caustics { grade, slots, sampling } = pass else {
        return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
    };
    if slots.len() != 3 {
        return Err(CausticsError::Sources.into());
    }
    if sampling.is_none() {
        return Err(EffectSpatialGpuError::MissingImageSampling);
    }
    grade.validate_lighting()?;
    let bytes = grade.scratch_bytes(extent).ok_or(CausticsError::Budget)? as u64;
    let field = grade.has_surface(slots[1].is_some());
    let project = grade.projects_light(slots[1].is_some());
    // Each unreferenced storage binding still requires one valid word.
    let plane = if field { bytes / 2 } else { 4 };
    let draws = 1 + 3 * u32::from(field) + u32::from(project);
    let p = grade.parameters();
    let taps = u32::from(p.blur > 0.) * 8 + u32::from(slots[2].is_some() && p.sky_intensity > 0.);
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    Ok(ResourcePlan {
        draws,
        draw_pixels: pixels * u64::from(draws + taps),
        scratch_bytes: 2 * plane + UNIFORM_BYTES,
        private_textures: 0,
        largest_buffer: plane.max(UNIFORM_BYTES),
        largest_storage_binding: plane,
    })
}

pub(crate) struct CausticsGpu(ImageStages<Cells, 5, 2>);
impl CausticsGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            LABEL,
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("caustics.wgsl")
            ),
            [
                "height_field",
                "horizontal",
                "vertical",
                "project_light",
                "shade",
            ],
            2,
        ))
    }

    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), EffectSpatialGpuError> {
        let MultiSourceJob { device, encoder, primary, output, sources, pass } = job;
        let EffectGpuSpatialPass::Caustics { grade, sampling, .. } = pass else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let (width, height) = (primary.width(), primary.height());
        let extent = EffectFrameExtent::new(width, height);
        let resources = plan(pass, extent)?;
        let limits = device.limits();
        if !resources.fits(&limits)
            || limits.max_storage_buffers_per_shader_stage < 2
            || limits.max_uniform_buffer_binding_size < UNIFORM_BYTES
            || limits.max_compute_workgroups_per_dimension < width.max(height).div_ceil(8)
            || !primary.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !output.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass("caustics_resources"));
        }
        let roles: [Option<SourceRaster<'_>>; 3] =
            sources.try_into().map_err(|_| CausticsError::Sources)?;
        let c = grade.controls(
            extent,
            sampling,
            roles.map(|slot| {
                slot.map(|s| CausticsRaster {
                    extent: EffectFrameExtent::new(s.texture.width(), s.texture.height()),
                    sampling: s.sampling,
                    transform: s.transform,
                })
            }),
        )?;
        let storage = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(LABEL),
                size: resources.largest_storage_binding,
                usage: wgpu::BufferUsages::STORAGE | usage,
                mapped_at_creation: false,
            })
        };
        let heights = storage(wgpu::BufferUsages::empty());
        let flux = storage(wgpu::BufferUsages::COPY_DST);
        let [bed, water, sky] =
            roles.map(|role| role.map_or(primary, |s| s.texture).create_view(&Default::default()));
        let group = self.0.bind(
            device,
            &bed,
            &output.create_view(&Default::default()),
            &c.cells(),
            &[
                wgpu::BindGroupEntry { binding: 3, resource: heights.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: flux.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&water),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&sky),
                },
            ],
        );
        let (gx, gy) = (width.div_ceil(8), height.div_ceil(8));
        if grade.has_surface(roles[1].is_some()) {
            self.0.dispatch(encoder, &group, 0, gx, gy);
            self.0.dispatch(encoder, &group, 1, height.div_ceil(64), width.div_ceil(128));
            self.0.dispatch(encoder, &group, 2, width.div_ceil(64), height.div_ceil(128));
            if grade.projects_light(roles[1].is_some()) {
                encoder.clear_buffer(&flux, 0, None);
                self.0.dispatch(encoder, &group, 3, gx, gy);
            }
        }
        self.0.dispatch(encoder, &group, 4, gx, gy);
        Ok(())
    }
}
