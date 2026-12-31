//! Original-depth aperture bands. Geometry and budgets share the CPU plan.
use crate::{
    gpu_command::GpuCommandEncoder,
    multi_source_gpu::ResourcePlan,
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{
    field_depth::{FieldDepthError, FieldDepthGrade},
    EffectFrameExtent,
};

const LABEL: &str = "mondrian.field-depth";
type Controls = [[u32; 4]; 11];
const UNIFORM: u64 = size_of::<Controls>() as u64;

pub(crate) fn plan(
    grade: FieldDepthGrade,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let layout = grade.plan(extent)?;
    let cells = u64::from(layout.cell_count().max(1));
    let binding = cells * 32;
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    Ok(ResourcePlan {
        draws: 1 + u32::from(layout.cell_count() > 0),
        draw_pixels: pixels * (1 + u64::from(layout.level_count())),
        scratch_bytes: UNIFORM + 2 * binding,
        private_textures: 0,
        largest_buffer: binding.max(UNIFORM),
        largest_storage_binding: binding,
    })
}

pub(crate) struct FieldDepthGpu(ImageStages<Controls, 2, 2>);
impl FieldDepthGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            LABEL,
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("native_depth.wgsl"),
                "\n",
                include_str!("field_depth.wgsl")
            ),
            ["reduce_apertures", "field_depth"],
            1,
        ))
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        grade: FieldDepthGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        let extent = EffectFrameExtent::new(source.width(), source.height());
        let resource = plan(grade, extent)?;
        let layout = grade.plan(extent)?;
        let controls = layout.controls();
        if !crate::data_plane_gpu::valid_grids(source, auxiliary, destination) {
            return Err(FieldDepthError::Grid.into());
        }
        let limits = device.limits();
        let gx = controls[1][3].max(1);
        let gy = layout.reduce_groups().div_ceil(gx);
        let (x, y) = (source.width().div_ceil(8), source.height().div_ceil(8));
        if !resource.fits(&limits)
            || limits.max_storage_buffers_per_shader_stage < 2
            || limits.max_compute_workgroup_storage_size < 4096
            || limits.max_uniform_buffer_binding_size < UNIFORM
            || limits.max_compute_workgroups_per_dimension < gx.max(gy).max(x).max(y)
        {
            return Err(FieldDepthError::Budget.into());
        }
        let layer = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(LABEL),
                size: resource.largest_storage_binding,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        let layers = layer();
        let visibility = layer();
        let bindings = self.0.bind(
            device,
            &source.create_view(&Default::default()),
            &destination.create_view(&Default::default()),
            &controls,
            &[
                wgpu::BindGroupEntry { binding: 3, resource: layers.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: visibility.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(
                        &auxiliary.create_view(&Default::default()),
                    ),
                },
            ],
        );
        if gy > 0 {
            self.0.dispatch(encoder, &bindings, 0, gx, gy);
        }
        self.0.dispatch(encoder, &bindings, 1, x, y);
        Ok(())
    }
}
