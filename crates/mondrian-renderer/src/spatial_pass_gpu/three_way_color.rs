//! Three-way grading. Only an active neighbourhood requires a mask surface.
//! Both the renderer and the memory planner consume this same pass schedule.
use super::EffectSpatialGpuError;
use crate::dual_texture_pass::{mask_bytes, mask_texture, DualTexturePass};
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{EffectFrameExtent, ThreeWayColorGrade};
use std::sync::OnceLock;

const SHADER: &str = concat!(
    include_str!("../raster_pattern.wgsl"),
    "\n",
    include_str!("rounded_f32.wgsl"),
    "\n",
    include_str!("../masked_box_blur.wgsl"),
    "\n",
    include_str!("three_way_color.wgsl")
);
type Controls = [[f32; 4]; 20];
const CONTROL_BYTES: u64 = size_of::<Controls>() as u64;

#[derive(Clone, Copy)]
pub(crate) enum ThreeWayColorPlan {
    Direct,
    Edge,
    Separable,
}

impl ThreeWayColorPlan {
    pub(crate) fn new(grade: &ThreeWayColorGrade) -> Self {
        if grade.is_identity() || grade.required_input_halo_pixels() == 0 {
            Self::Direct
        } else if grade.soften_radius() > 0 {
            Self::Separable
        } else {
            Self::Edge
        }
    }
    pub(crate) fn draws(self) -> u32 {
        match self {
            Self::Direct => 1,
            Self::Edge => 2,
            Self::Separable => 4,
        }
    }
    pub(crate) fn scratch_textures(self) -> u64 {
        match self {
            Self::Direct => 0,
            Self::Edge => 1,
            Self::Separable => 2,
        }
    }

    pub(crate) fn scratch_bytes(self, extent: EffectFrameExtent) -> u64 {
        let planes = self.scratch_textures();
        mask_bytes([extent.width(), extent.height()])
            .saturating_mul(planes)
            .saturating_add(CONTROL_BYTES * u64::from(self.draws()))
    }
}

#[derive(Default)]
pub(super) struct ThreeWayColorGpu {
    select: OnceLock<DualTexturePass>,
    horizontal: OnceLock<DualTexturePass>,
    vertical: OnceLock<DualTexturePass>,
    finish: OnceLock<DualTexturePass>,
}

impl ThreeWayColorGpu {
    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: &ThreeWayColorGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> Result<(), EffectSpatialGpuError> {
        use wgpu::TextureFormat::{R32Float, Rgba32Float};
        if source == destination
            || source.size() != destination.size()
            || source.format() != Rgba32Float
            || destination.format() != Rgba32Float
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "three_way_color_texture",
            ));
        }
        let controls: Controls = grade.gpu_controls();
        let bytes = bytemuck::bytes_of(&controls);
        let build = |entry, format| {
            DualTexturePass::new(
                device,
                "mondrian.three_way_color",
                SHADER,
                entry,
                format,
                CONTROL_BYTES,
            )
        };
        let plan = ThreeWayColorPlan::new(grade);
        let extent = [source.width(), source.height()];
        let mask;
        let secondary = match plan {
            ThreeWayColorPlan::Direct => source,
            ThreeWayColorPlan::Edge | ThreeWayColorPlan::Separable => {
                mask = mask_texture(device, extent, "mondrian.three_way_color.mask");
                self.select
                    .get_or_init(|| build("fs_select", R32Float))
                    .draw(device, encoder, source, source, &mask, bytes);
                if matches!(plan, ThreeWayColorPlan::Separable) {
                    let row = mask_texture(device, extent, "mondrian.three_way_color.row");
                    self.horizontal
                        .get_or_init(|| build("fs_horizontal", R32Float))
                        .draw(device, encoder, source, &mask, &row, bytes);
                    self.vertical
                        .get_or_init(|| build("fs_vertical", R32Float))
                        .draw(device, encoder, source, &row, &mask, bytes);
                }
                &mask
            }
        };
        self.finish.get_or_init(|| build("fs_finish", Rgba32Float)).draw(
            device,
            encoder,
            source,
            secondary,
            destination,
            bytes,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn three_way_color_dci_masks_are_scalar_and_controls_are_per_draw() {
        let extent = EffectFrameExtent::new(4096, 2160);
        for (plan, draws, total) in [
            (ThreeWayColorPlan::Direct, 1, 320),
            (ThreeWayColorPlan::Edge, 2, 35_390_080),
            (ThreeWayColorPlan::Separable, 4, 70_780_160),
        ] {
            assert_eq!(plan.draws(), draws);
            assert_eq!(plan.scratch_bytes(extent), total);
        }
    }
}
