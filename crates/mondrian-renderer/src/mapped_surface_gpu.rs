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

// All surface programs use the triangle emitted by TexturePass::draw_bound.
// Assemble the full module once, including dependencies in declaration order.
macro_rules! surface_shader {
    ($($source:literal),+ $(,)?) => {
        concat!(include_str!("fullscreen_triangle.wgsl"), $("\n", include_str!($source)),+)
    };
}

const FRAGMENT_ENTRY: &str = "fs_main";
const LIGHTING: &str = surface_shader!("lighting_effects.wgsl");
const SURFACE: &str = surface_shader!("surface_map.wgsl");
const ENVIRONMENT: &str = surface_shader!(
    "spatial_pass_gpu/rounded_f32.wgsl",
    "spatial_pass_gpu/vr_sampling.wgsl",
    "environment_map.wgsl",
);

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
                            LIGHTING,
                            FRAGMENT_ENTRY,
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
                            ENVIRONMENT,
                            FRAGMENT_ENTRY,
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
                            SURFACE,
                            FRAGMENT_ENTRY,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dual_texture_pass::VERTEX_ENTRY;
    use naga::{AddressSpace, ImageClass, ImageDimension, ScalarKind, ShaderStage, TypeInner};

    #[test]
    fn mapped_surfaces_match_dual_texture_pipeline_entries_and_layout() {
        for (name, source, bytes) in [
            (
                "environment_map",
                ENVIRONMENT,
                ENVIRONMENT_MAP_CONTROL_BYTES,
            ),
            ("surface_map", SURFACE, SURFACE_MAP_CONTROL_BYTES),
            ("lighting_effects", LIGHTING, LIGHTING_CONTROL_BYTES),
        ] {
            let module = naga::front::wgsl::parse_str(source)
                .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(source)));
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));

            // A standalone fragment validates even if the host's vertex
            // entry is missing. Check the entries chosen by the renderer.
            for (entry, stage) in [
                (VERTEX_ENTRY, ShaderStage::Vertex),
                (FRAGMENT_ENTRY, ShaderStage::Fragment),
            ] {
                assert!(
                    module.entry_points.iter().any(|e| e.stage == stage && e.name == entry),
                    "{name} missing {entry}"
                );
            }
            let mut seen = [false; 3];
            for (_, var) in module.global_variables.iter() {
                let Some(binding) = &var.binding else {
                    continue;
                };
                assert_eq!(binding.group, 0, "{name}");
                let ty = &module.types[var.ty].inner;
                match binding.binding {
                    0 | 1 => assert!(
                        matches!(
                            ty,
                            TypeInner::Image {
                                dim: ImageDimension::D2,
                                arrayed: false,
                                class: ImageClass::Sampled {
                                    kind: ScalarKind::Float,
                                    multi: false
                                },
                            }
                        ),
                        "{name} texture {}",
                        binding.binding
                    ),
                    2 => {
                        assert_eq!(var.space, AddressSpace::Uniform, "{name}");
                        let TypeInner::Struct { span, .. } = ty else {
                            panic!("{name} missing uniform structure");
                        };
                        assert_eq!(u64::from(*span), bytes, "{name}");
                    }
                    other => panic!("{name} unexpected binding {other}"),
                }
                seen[binding.binding as usize] = true;
            }
            assert_eq!(seen, [true; 3], "{name}");
        }
    }
}
