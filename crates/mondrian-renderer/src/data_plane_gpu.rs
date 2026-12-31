//! Native data visualization and depth / ID matte. No storage readback or host mask staging.
use crate::gpu_command::GpuCommandEncoder;
use crate::multi_source_gpu::ResourcePlan;
use crate::spatial_driver::GPU_SPATIAL_MAX_RASTER_DIMENSION;
use crate::spatial_pass_gpu::{EffectSpatialGpuError, ImageStages};
use mondrian_effects::{
    data_plane::{DataMatteError, DataPlaneOperation},
    EffectFrameExtent,
};

type Controls = [[u32; 4]; 2];
const LABEL: &str = "mondrian.data_plane";
const UNIFORM_BYTES: u64 = size_of::<Controls>() as u64;

/// Only pass-private bytes. Both resident source textures and the main
/// output belong to the outer chain.
pub(crate) fn plan(
    grade: impl Into<DataPlaneOperation>,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let filter = match grade.into() {
        DataPlaneOperation::Occlusion(grade) => {
            return crate::ambient_occlusion_gpu::plan(grade, extent)
        }
        DataPlaneOperation::FieldDepth(grade) => {
            return crate::field_depth_gpu::plan(grade, extent)
        }
        DataPlaneOperation::MultiId(grade) => grade.required_input_halo_pixels() != 0,
        DataPlaneOperation::Matte(grade) => grade.required_input_halo_pixels() != 0,
        DataPlaneOperation::Extract(_) => false,
    };
    let (w, h) = (extent.width(), extent.height());
    if w == 0 || h == 0 || w.max(h) > GPU_SPATIAL_MAX_RASTER_DIMENSION {
        return Err(DataMatteError::InvalidGrid.into());
    }
    let pixels = u64::from(w) * u64::from(h);
    let plane = if filter { pixels * 4 } else { 4 };
    Ok(ResourcePlan {
        draws: if filter { 2 } else { 1 },
        draw_pixels: pixels * if filter { 2 } else { 1 },
        scratch_bytes: UNIFORM_BYTES + plane,
        private_textures: 0,
        largest_buffer: plane.max(UNIFORM_BYTES),
        largest_storage_binding: plane,
    })
}

/// Center-index products fit u32, including midpoint ties between
/// different-sized native grids. The final output is always independent.
pub(crate) fn valid_grids(
    source: &wgpu::Texture,
    auxiliary: &wgpu::Texture,
    destination: &wgpu::Texture,
) -> bool {
    source.size() == destination.size()
        && source.width().checked_mul(auxiliary.width()).is_some()
        && source.height().checked_mul(auxiliary.height()).is_some()
        && [source, auxiliary, destination].iter().all(|t| {
            t.format() == wgpu::TextureFormat::Rgba32Float
                && t.dimension() == wgpu::TextureDimension::D2
                && t.depth_or_array_layers() == 1
                && t.sample_count() == 1
        })
        && source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        && auxiliary.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        && destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
}

pub(crate) struct DataPlaneGpu(ImageStages<Controls, 7, 1>);

impl DataPlaneGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            LABEL,
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("depth_range.wgsl"),
                "\n",
                include_str!("data_plane.wgsl"),
                "\n",
                include_str!("channel_extract.wgsl"),
                "\n",
                include_str!("multi_id.wgsl")
            ),
            [
                "direct",
                "horizontal",
                "vertical",
                "extract_channel",
                "weighted_direct",
                "weighted_horizontal",
                "weighted_vertical",
            ],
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
        grade: impl Into<DataPlaneOperation>,
    ) -> Result<(), EffectSpatialGpuError> {
        let grade = grade.into();
        let (controls, direct) = match grade {
            DataPlaneOperation::MultiId(g) => (g.gpu_controls(), 4),
            DataPlaneOperation::Matte(g) => (g.gpu_controls(), 0),
            DataPlaneOperation::Extract(g) => (g.gpu_controls(), 3),
            DataPlaneOperation::Occlusion(_) | DataPlaneOperation::FieldDepth(_) => {
                return Err(DataMatteError::InvalidGrid.into())
            }
        };
        let (width, height) = (source.width(), source.height());
        let resources = plan(grade, EffectFrameExtent::new(width, height))?;
        if !valid_grids(source, auxiliary, destination) {
            return Err(DataMatteError::InvalidGrid.into());
        }
        let limits = device.limits();
        if !resources.fits(&limits)
            || limits.max_storage_buffers_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < UNIFORM_BYTES
            || limits.max_compute_workgroups_per_dimension < width.max(height).div_ceil(8)
        {
            return Err(DataMatteError::StorageLimit.into());
        }

        let scratch = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: resources.largest_storage_binding,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let group = self.0.bind(
            device,
            &source.create_view(&Default::default()),
            &destination.create_view(&Default::default()),
            &controls,
            &[
                wgpu::BindGroupEntry { binding: 3, resource: scratch.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(
                        &auxiliary.create_view(&Default::default()),
                    ),
                },
            ],
        );
        if resources.draws == 1 {
            self.0.dispatch(
                encoder,
                &group,
                direct,
                width.div_ceil(8),
                height.div_ceil(8),
            );
        } else if matches!(grade, DataPlaneOperation::MultiId(_)) {
            for step in [5, 6] {
                self.0.dispatch(
                    encoder,
                    &group,
                    step,
                    width.div_ceil(16),
                    height.div_ceil(16),
                );
            }
        } else {
            let span = controls[1][2];
            self.0.dispatch(
                encoder,
                &group,
                1,
                width.div_ceil(span).div_ceil(8),
                height.div_ceil(8),
            );
            self.0.dispatch(
                encoder,
                &group,
                2,
                width.div_ceil(8),
                height.div_ceil(span).div_ceil(8),
            );
        }
        Ok(())
    }
}
