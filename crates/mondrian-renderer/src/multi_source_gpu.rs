//! Bind ordered image ports for a spatial step, including steps in a temporal program.
//! The resource table owns each image once. Ports borrow it independently, preserving
//! repetitions and holes without changing either the primary grid or the slot numbers.

use crate::gpu_command::GpuCommandEncoder;
use crate::gpu_compositor::{GpuCompositeError, GpuSpatialAuxiliaryRaster};
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use crate::{GpuColorFrameResourceTable, GpuColorFrameWgpuResource};
use mondrian_core::ImageSampling;
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass};
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub(crate) struct SourceRaster<'a> {
    pub(crate) texture: &'a wgpu::Texture,
    pub(crate) sampling: ImageSampling,
    pub(crate) transform: [f32; 6],
}

pub(crate) fn resolve_sources<'a>(
    slots: &[Option<u32>],
    bindings: &[GpuSpatialAuxiliaryRaster<'_>],
    table: &'a GpuColorFrameResourceTable<GpuColorFrameWgpuResource>,
) -> Result<Vec<Option<SourceRaster<'a>>>, GpuCompositeError> {
    slots
        .iter()
        .map(|slot| {
            let Some(slot) = *slot else { return Ok(None) };
            let mut candidates = bindings.iter().filter(|binding| binding.slot == slot);
            let invalid = || GpuCompositeError::SpatialChainFailed {
                pass: "spatial_auxiliary_bindings",
                detail: format!("expected exactly one raster for slot {slot}"),
            };
            let binding = candidates.next().ok_or_else(invalid)?;
            if candidates.next().is_some() {
                return Err(invalid());
            }
            let frame = table.get(binding.frame).map_err(GpuCompositeError::ResourceTable)?;
            Ok(Some(SourceRaster {
                texture: &frame.resource().texture,
                sampling: binding.sampling,
                transform: binding.transform,
            }))
        })
        .collect()
}

pub(crate) struct MultiSourceJob<'a> {
    pub(crate) device: &'a wgpu::Device,
    pub(crate) encoder: &'a mut dyn GpuCommandEncoder,
    pub(crate) pass: &'a EffectGpuSpatialPass,
    pub(crate) primary: &'a wgpu::Texture,
    pub(crate) output: &'a wgpu::Texture,
    pub(crate) sources: &'a [Option<SourceRaster<'a>>],
}

/// Auxiliary textures are owned by their upstream producers. Only private
/// resources and the primary pair are charged to this pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResourcePlan {
    pub(crate) draws: u32,
    pub(crate) draw_pixels: u64,
    pub(crate) scratch_bytes: u64,
    pub(crate) private_textures: u32,
    pub(crate) largest_buffer: u64,
    pub(crate) largest_storage_binding: u64,
}

impl ResourcePlan {
    pub(crate) fn working_bytes(self, extent: EffectFrameExtent) -> u64 {
        u64::from(extent.width())
            .saturating_mul(u64::from(extent.height()))
            .saturating_mul(32)
            .saturating_add(self.scratch_bytes)
    }

    pub(crate) fn fits(self, limits: &wgpu::Limits) -> bool {
        self.largest_buffer <= limits.max_buffer_size
            && self.largest_storage_binding <= limits.max_storage_buffer_binding_size
            && self.largest_storage_binding <= self.largest_buffer
    }
}

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, EffectSpatialGpuError> {
    match pass {
        EffectGpuSpatialPass::Caustics { .. } => crate::caustics_gpu::plan(pass, extent),
        EffectGpuSpatialPass::CardField { .. } => crate::card_field_gpu::plan(pass, extent),
        EffectGpuSpatialPass::Shatter { .. } => crate::shatter_gpu::plan(pass, extent),
        EffectGpuSpatialPass::Foam { .. } => crate::foam_gpu::plan(pass, extent),
        EffectGpuSpatialPass::TimeDisplacement { .. } => {
            crate::time_displacement_gpu::result::plan(pass, extent)
        }
        EffectGpuSpatialPass::WaveWorld { .. } => crate::wave_world_gpu::plan(pass, extent),
        EffectGpuSpatialPass::StabilizationReprojection { .. } => {
            crate::stabilization_gpu::plan(pass, extent)
        }
        EffectGpuSpatialPass::Fog3D { .. } => crate::fog3d_gpu::plan(pass, extent),
        EffectGpuSpatialPass::VideoCollage { .. } => crate::video_collage_gpu::plan(pass, extent),
        _ => Err(EffectSpatialGpuError::UnsupportedPass(pass.name())),
    }
}

#[derive(Default)]
pub(crate) struct MultiSourceGpu {
    caustics: OnceLock<crate::caustics_gpu::CausticsGpu>,
    card_field: OnceLock<crate::card_field_gpu::CardFieldGpu>,
    shatter: OnceLock<crate::shatter_gpu::ShatterGpu>,
    foam: OnceLock<crate::foam_gpu::FoamGpu>,
    time_displacement: OnceLock<crate::time_displacement_gpu::result::Publish>,
    wave_world: OnceLock<crate::wave_world_gpu::WaveWorldGpu>,
    stabilization: OnceLock<crate::stabilization_gpu::Reproject>,
    fog: OnceLock<crate::fog3d_gpu::Fog3DGpu>,
    collage: OnceLock<crate::video_collage_gpu::VideoCollageGpu>,
}

impl MultiSourceGpu {
    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), EffectSpatialGpuError> {
        let pass = job.pass;
        let slots = pass
            .multi_source_slots()
            .ok_or(EffectSpatialGpuError::UnsupportedPass(pass.name()))?;
        if slots.len() != job.sources.len()
            || slots
                .iter()
                .zip(job.sources)
                .any(|(slot, source)| slot.is_some() != source.is_some())
        {
            return Err(EffectSpatialGpuError::MissingAuxiliaryInput);
        }
        if job.primary.size() != job.output.size()
            || job.primary.format() != wgpu::TextureFormat::Rgba32Float
            || job.output.format() != job.primary.format()
            || job.sources.iter().flatten().any(|src| {
                src.texture.format() != job.primary.format()
                    || !src.texture.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
                    || !src.transform.iter().all(|x| x.is_finite())
            })
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        }
        match pass {
            EffectGpuSpatialPass::Caustics { .. } => self
                .caustics
                .get_or_init(|| crate::caustics_gpu::CausticsGpu::new(job.device))
                .record(job),
            EffectGpuSpatialPass::TimeDisplacement { .. } => self
                .time_displacement
                .get_or_init(|| crate::time_displacement_gpu::result::Publish::new(job.device))
                .record(job),
            EffectGpuSpatialPass::WaveWorld { .. } => self
                .wave_world
                .get_or_init(|| crate::wave_world_gpu::WaveWorldGpu::new(job.device))
                .record(job),
            EffectGpuSpatialPass::StabilizationReprojection { .. } => self
                .stabilization
                .get_or_init(|| crate::stabilization_gpu::Reproject::new(job.device))
                .record(job),
            EffectGpuSpatialPass::Fog3D { .. } => {
                self.fog.get_or_init(|| crate::fog3d_gpu::Fog3DGpu::new(job.device)).record(job)
            }
            EffectGpuSpatialPass::CardField { .. } => self
                .card_field
                .get_or_init(|| crate::card_field_gpu::CardFieldGpu::new(job.device))
                .record(job),
            EffectGpuSpatialPass::Shatter { .. }
                if !crate::shatter_gpu::supported(&job.device.limits()) =>
            {
                Err(EffectSpatialGpuError::UnsupportedPass("shatter_device"))
            }
            EffectGpuSpatialPass::Shatter { .. } => self
                .shatter
                .get_or_init(|| crate::shatter_gpu::ShatterGpu::new(job.device))
                .record(job),
            EffectGpuSpatialPass::Foam { .. } => {
                self.foam.get_or_init(|| crate::foam_gpu::FoamGpu::new(job.device)).record(job)
            }
            EffectGpuSpatialPass::VideoCollage { .. } => self
                .collage
                .get_or_init(|| crate::video_collage_gpu::VideoCollageGpu::new(job.device))
                .record(job),
            _ => Err(EffectSpatialGpuError::UnsupportedPass(pass.name())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_source_limits_charge_the_pair_and_private_bytes_once() {
        let plan = ResourcePlan {
            draws: 1,
            draw_pixels: 12,
            scratch_bytes: 4096,
            private_textures: 1,
            largest_buffer: 2048,
            largest_storage_binding: 1024,
        };
        assert_eq!(plan.working_bytes(EffectFrameExtent::new(4, 3)), 4480);
        let mut limits = wgpu::Limits {
            max_buffer_size: 2048,
            max_storage_buffer_binding_size: 1024,
            ..Default::default()
        };
        assert!(plan.fits(&limits));
        limits.max_buffer_size -= 1;
        assert!(!plan.fits(&limits));
        limits.max_buffer_size += 1;
        limits.max_storage_buffer_binding_size -= 1;
        assert!(!plan.fits(&limits));
    }
}
