//! Bounded tiles keep a 2000-tap film-size integration from becoming a
//! single uninterruptible device dispatch. All batches share one disk.
use crate::{
    data_plane_gpu::valid_grids,
    gpu_command::GpuCommandEncoder,
    multi_source_gpu::ResourcePlan,
    spatial_driver::GPU_SPATIAL_MAX_RASTER_DIMENSION,
    spatial_pass_gpu::{EffectSpatialGpuError, ScratchImageCompute},
};
use mondrian_effects::{
    ambient_occlusion::{AmbientOcclusionGrade, TILE},
    data_plane::DataMatteError,
    EffectFrameExtent,
};
use wgpu::util::DeviceExt as _;

type Controls = [[u32; 4]; 2];
const LABEL: &str = "mondrian.ambient-occlusion";
const GROUPS: u32 = TILE / 8;
const UNIFORM_BYTES: u64 = size_of::<Controls>() as u64;
const _: () = assert!(TILE == 64);

struct Schedule {
    tiles: u32,
    batch: u32,
}

impl Schedule {
    fn new(
        grade: AmbientOcclusionGrade,
        extent: EffectFrameExtent,
    ) -> Result<Self, EffectSpatialGpuError> {
        let (w, h) = (extent.width(), extent.height());
        if w == 0 || h == 0 || w.max(h) > GPU_SPATIAL_MAX_RASTER_DIMENSION {
            return Err(DataMatteError::InvalidGrid.into());
        }
        let tiles = w.div_ceil(TILE) * h.div_ceil(TILE);
        let batch =
            ((1 << 26) / (TILE * TILE * grade.settings().samples)).clamp(1, 1024).min(tiles);
        Ok(Self { tiles, batch })
    }
}

pub(crate) fn plan(
    grade: AmbientOcclusionGrade,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    let s = Schedule::new(grade, extent)?;
    let draws = s.tiles.div_ceil(s.batch);
    let disk = grade.scratch_bytes();
    Ok(ResourcePlan {
        draws,
        draw_pixels: u64::from(extent.width()) * u64::from(extent.height()),
        scratch_bytes: disk + u64::from(draws) * UNIFORM_BYTES,
        private_textures: 0,
        largest_buffer: disk.max(UNIFORM_BYTES),
        largest_storage_binding: disk,
    })
}

pub(crate) struct AmbientOcclusionGpu(ScratchImageCompute<Controls, 2, 2>);

impl AmbientOcclusionGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self(ScratchImageCompute::new(
            device,
            LABEL,
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                "\n",
                include_str!("ambient_occlusion.wgsl")
            ),
            ["standalone", "multiply"],
        ))
    }

    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        source: &wgpu::Texture,
        auxiliary: &wgpu::Texture,
        destination: &wgpu::Texture,
        grade: AmbientOcclusionGrade,
    ) -> Result<(), EffectSpatialGpuError> {
        if !valid_grids(source, auxiliary, destination)
            || auxiliary.width().min(auxiliary.height()) < 2
        {
            return Err(DataMatteError::InvalidGrid.into());
        }
        let extent = EffectFrameExtent::new(source.width(), source.height());
        let s = Schedule::new(grade, extent)?;
        let limits = device.limits();
        if !plan(grade, extent)?.fits(&limits)
            || limits.max_storage_buffers_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < UNIFORM_BYTES
            || limits.max_compute_workgroups_per_dimension < s.batch * GROUPS
        {
            return Err(DataMatteError::StorageLimit.into());
        }
        let table = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: bytemuck::cast_slice(&grade.disk()),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let views = [source, auxiliary, destination].map(|t| t.create_view(&Default::default()));
        let stage = usize::from(grade.settings().camera.composite);
        for first in (0..s.tiles).step_by(s.batch as usize) {
            let group = self.0.bind(
                device,
                [&views[0], &views[1]],
                &views[2],
                &grade.gpu_controls(first),
                &table,
            );
            self.0.dispatch(
                encoder,
                &group,
                stage,
                (s.tiles - first).min(s.batch) * GROUPS,
                GROUPS,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_effects::ambient_occlusion::{
        camera::{Camera, CameraRequest, Eye},
        Kernel, Settings,
    };
    #[test]
    fn ambient_occlusion_plans_only_the_shared_disk_and_live_uniforms() {
        let g = AmbientOcclusionGrade::new(Settings {
            camera: CameraRequest {
                camera: Camera::FromFile,
                eye: Eye::Default,
                composite: true,
            },
            kernel: Kernel::Uniform,
            radius: 5.,
            samples: 2000,
            gamma: 1.,
            lift: 0.,
            tint: [1.; 3],
        })
        .unwrap();
        let extent = EffectFrameExtent::new(4096, 2160);
        let budget = plan(g, extent).unwrap();
        assert_eq!(budget.draws, 272);
        assert_eq!(budget.draw_pixels, 4096 * 2160);
        assert_eq!(budget.private_textures, 0);
        assert_eq!(budget.largest_storage_binding, 2016 * 8);
        assert_eq!(budget.scratch_bytes, 2016 * 8 + 272 * 32);
        assert!(plan(g, EffectFrameExtent::new(u32::MAX, 1)).is_err());
    }
}
