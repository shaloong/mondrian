//! Only shape records and ordered tile indexes cross from the simulation.
//! Texture, reflection and advection read resident device images directly.
use crate::{
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_pass_gpu::{EffectSpatialGpuError as Error, ImageStages},
};
use mondrian_core::ImageSampling;
use mondrian_effects::{
    foam::{FoamTiles, FoamUniform},
    EffectFrameExtent, EffectGpuSpatialPass, IDENTITY_AFFINE,
};
use wgpu::util::DeviceExt as _;

const SHADER: &str = concat!(
    include_str!("float_pair.wgsl"),
    "\n",
    include_str!("picture_sampling.wgsl"),
    "\n",
    include_str!("foam.wgsl")
);
const GROUP: u32 = 8;

fn estimate(table: &FoamTiles, extent: EffectFrameExtent) -> ResourcePlan {
    let shape = size_of_val(table.records()) as u64;
    let indices = size_of_val(table.bins()) as u64;
    let controls = size_of::<FoamUniform>() as u64;
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    let tested = (table.references() as u64) * 16 * 16;
    ResourcePlan {
        draws: 1,
        draw_pixels: pixels + tested,
        scratch_bytes: shape + indices + controls,
        private_textures: 0,
        largest_buffer: shape.max(indices).max(controls),
        largest_storage_binding: shape.max(indices),
    }
}

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, Error> {
    let EffectGpuSpatialPass::Foam { grade, slots, sampling } = pass else {
        return Err(Error::UnsupportedPass(pass.name()));
    };
    let sampling = sampling.ok_or(Error::MissingImageSampling)?;
    let slots: &[_; 3] = slots.as_ref().try_into().map_err(|_| Error::MissingAuxiliaryInput)?;
    // Grid and affine affect UVs only. Bounds depend solely on flow presence.
    let sources =
        slots.map(|slot| slot.map(|_| (extent, ImageSampling::UNIT_SQUARE, IDENTITY_AFFINE)));
    let table = grade.tiles(extent, sampling, sources)?;
    Ok(estimate(&table, extent))
}

pub(crate) struct FoamGpu {
    stages: ImageStages<FoamUniform, 1, 2>,
}

impl FoamGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self {
            stages: ImageStages::new(device, "mondrian.foam", SHADER, ["draw_foam"], 3),
        }
    }
    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), Error> {
        let MultiSourceJob { device, encoder, pass, primary, output, sources } = job;
        let EffectGpuSpatialPass::Foam { grade, sampling, .. } = pass else {
            return Err(Error::UnsupportedPass(pass.name()));
        };
        let extent = EffectFrameExtent::new(primary.width(), primary.height());
        let sources: &[_; 3] = sources.try_into().map_err(|_| Error::MissingAuxiliaryInput)?;
        let maps = sources.map(|s| {
            s.map(|r| {
                (
                    EffectFrameExtent::new(r.texture.width(), r.texture.height()),
                    r.sampling,
                    r.transform,
                )
            })
        });
        let table = grade.tiles(extent, sampling.ok_or(Error::MissingImageSampling)?, maps)?;
        let budget = estimate(&table, extent);
        let limits = device.limits();
        let [x, y] = [extent.width(), extent.height()].map(|v| v.div_ceil(GROUP));
        if !budget.fits(&limits)
            || budget.working_bytes(extent)
                > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || x.max(y) > limits.max_compute_workgroups_per_dimension
            || limits.max_compute_invocations_per_workgroup < GROUP * GROUP
            || limits.max_compute_workgroup_size_x < GROUP
            || limits.max_compute_workgroup_size_y < GROUP
            || limits.max_storage_buffers_per_shader_stage < 2
            || limits.max_sampled_textures_per_shader_stage < 4
            || limits.max_storage_textures_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < size_of::<FoamUniform>() as u64
            || primary == output
            || !primary.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !output.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
            || sources.iter().flatten().any(|s| s.texture == output)
        {
            return Err(Error::UnsupportedPass("foam_device"));
        }
        let buffers = [
            bytemuck::cast_slice(table.records()),
            bytemuck::cast_slice(table.bins()),
        ]
        .map(|contents| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("mondrian.foam.geometry"),
                contents,
                usage: wgpu::BufferUsages::STORAGE,
            })
        });
        let views = sources
            .map(|source| source.map_or(primary, |s| s.texture).create_view(&Default::default()));
        let extra: [_; 5] = std::array::from_fn(|i| wgpu::BindGroupEntry {
            binding: 3 + i as u32,
            resource: if i < 2 {
                buffers[i].as_entire_binding()
            } else {
                wgpu::BindingResource::TextureView(&views[i - 2])
            },
        });
        let group = self.stages.bind(
            device,
            &primary.create_view(&Default::default()),
            &output.create_view(&Default::default()),
            table.controls(),
            &extra,
        );
        self.stages.dispatch(encoder, &group, 0, x, y);
        Ok(())
    }
}
