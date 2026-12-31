//! One-draw surface shaders sharing the same primary/map texture contract.

use crate::dual_texture_pass::DualTexturePass;
use crate::gpu_command::GpuCommandEncoder;
use crate::spatial_pass_gpu::EffectSpatialGpuError;
use mondrian_effects::lighting_effects::{lighting_effects_gpu_controls, LightingBumpGrid};
use mondrian_effects::{EffectFrameExtent, EffectGpuSpatialPass, EffectRasterBounds};

use std::sync::OnceLock;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
pub(crate) const LIGHTING_CONTROL_BYTES: u64 = 26 * 16;

pub(crate) struct SurfaceInputs<'a> {
    pub(crate) source: &'a wgpu::Texture,
    pub(crate) destination: &'a wgpu::Texture,
    pub(crate) primary_extent: EffectFrameExtent,
    pub(crate) map: Option<(&'a wgpu::Texture, [f32; 6])>,
}

pub(crate) const ENVIRONMENT_MAP_CONTROL_BYTES: u64 = 5 * 16;
pub(crate) const SURFACE_MAP_CONTROL_BYTES: u64 = 10 * 16;

#[derive(Default)]
pub(crate) struct SurfacePipelines {
    lighting: OnceLock<DualTexturePass>,
    projection: OnceLock<DualTexturePass>,
    environment: OnceLock<DualTexturePass>,
}

impl SurfacePipelines {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        pass: &EffectGpuSpatialPass,
        inputs: SurfaceInputs<'_>,
    ) -> Result<(), EffectSpatialGpuError> {
        let SurfaceInputs { source, destination, primary_extent, map } = inputs;
        let label = pass.name();
        let stage = EffectFrameExtent::new(source.width(), source.height());
        let bounds = EffectRasterBounds::centered_on(primary_extent, stage).ok_or(
            EffectSpatialGpuError::UnsupportedPass("surface_stage_bounds"),
        )?;
        let (sampling, auxiliary) = match pass {
            EffectGpuSpatialPass::LightingEffects { sampling, auxiliary, .. }
            | EffectGpuSpatialPass::EnvironmentMap { sampling, auxiliary, .. }
            | EffectGpuSpatialPass::SurfaceMap { sampling, auxiliary, .. } => {
                (*sampling, *auxiliary)
            }
            _ => return Err(EffectSpatialGpuError::UnsupportedPass(label)),
        };
        let sampling = sampling.ok_or(EffectSpatialGpuError::MissingImageSampling)?;
        let (texture, grid) = match (auxiliary, map) {
            (None, None) => (source, None),
            (Some(policy), Some((texture, transform)))
                if transform.iter().all(|v| v.is_finite()) =>
            {
                (texture, Some((transform, policy)))
            }
            (Some(_), None) => return Err(EffectSpatialGpuError::MissingAuxiliaryInput),
            _ => return Err(EffectSpatialGpuError::UnsupportedPass("surface_map_input")),
        };
        if [source, texture, destination]
            .into_iter()
            .any(|texture| texture.format() != FORMAT)
            || destination.width() != stage.width()
            || destination.height() != stage.height()
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "surface_texture_format",
            ));
        }
        let (lighting, projection, environment);
        let (pipeline, controls): (&DualTexturePass, &[u8]) = match pass {
            EffectGpuSpatialPass::LightingEffects { grade, .. } => {
                let bump = grid.map(|(transform, policy)| LightingBumpGrid { policy, transform });
                lighting =
                    lighting_effects_gpu_controls(**grade, primary_extent, bounds, sampling, bump);
                (
                    self.lighting.get_or_init(|| {
                        DualTexturePass::new(
                            device,
                            label,
                            include_str!("lighting_effects.wgsl"),
                            "fs_main",
                            FORMAT,
                            LIGHTING_CONTROL_BYTES,
                        )
                    }),
                    bytemuck::cast_slice(&lighting),
                )
            }
            EffectGpuSpatialPass::EnvironmentMap { grade, .. } => {
                if !grade.accepts_map([texture.width(), texture.height()]) {
                    return Err(EffectSpatialGpuError::UnsupportedPass(
                        "environment_layout_mismatch",
                    ));
                }
                environment = grade.gpu_controls(bounds, sampling, grid.is_some());
                (
                    self.environment.get_or_init(|| {
                        DualTexturePass::new(
                            device,
                            label,
                            concat!(
                                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                                "\n",
                                include_str!("spatial_pass_gpu/vr_sampling.wgsl"),
                                "\n",
                                include_str!("environment_map.wgsl")
                            ),
                            "fs_main",
                            FORMAT,
                            ENVIRONMENT_MAP_CONTROL_BYTES,
                        )
                    }),
                    bytemuck::cast_slice(&environment),
                )
            }
            EffectGpuSpatialPass::SurfaceMap { grade, .. } => {
                projection = grade.gpu_controls(bounds, sampling, grid);
                (
                    self.projection.get_or_init(|| {
                        DualTexturePass::new(
                            device,
                            label,
                            include_str!("surface_map.wgsl"),
                            "fs_main",
                            FORMAT,
                            SURFACE_MAP_CONTROL_BYTES,
                        )
                    }),
                    bytemuck::cast_slice(&projection),
                )
            }
            _ => return Err(EffectSpatialGpuError::UnsupportedPass(label)),
        };
        pipeline.draw(device, encoder, source, texture, destination, controls);
        Ok(())
    }
}
