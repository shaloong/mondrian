//! Offset and soften coverage, tint once while composing the final output.
use crate::{dual_texture_pass::DualTexturePass, gpu_command::GpuCommandEncoder};
use mondrian_effects::{drop_shadow::DROP_SHADOW_BLUR_PASSES, DropShadowGrade, EffectFrameExtent};
use std::sync::OnceLock;

type Controls = [[f32; 4]; 3];
const CONTROL_BYTES: u64 = std::mem::size_of::<Controls>() as u64;
const BLOCK: u32 = 32;
const SHADER: &str = include_str!("drop_shadow.wgsl");

#[derive(Clone, Copy)]
pub(crate) struct ShadowPlan {
    size: [u32; 2],
    blocks: [Option<[u32; 2]>; 2],
    soft: bool,
}

fn pixels([w, h]: [u32; 2]) -> u64 {
    u64::from(w) * u64::from(h)
}

impl ShadowPlan {
    pub(crate) fn new(grade: DropShadowGrade, extent: EffectFrameExtent) -> Self {
        let size = [extent.width(), extent.height()];
        let radius = grade.blur_radius();
        let soft = radius > 0. && !grade.is_identity();
        // Only complete blocks are looked up. A partial last block is summed
        // from the original coverage plane, just like an unaligned first block.
        let blocks = [0, 1].map(|axis| {
            if !soft || radius < BLOCK as f32 || size[axis] < BLOCK {
                return None;
            }
            let mut dims = size;
            dims[axis] /= BLOCK;
            Some(dims)
        });
        Self { size, blocks, soft }
    }

    pub(crate) fn draws(self) -> u32 {
        if !self.soft {
            return 1;
        }
        2 + DROP_SHADOW_BLUR_PASSES * (2 + self.blocks.iter().flatten().count() as u32)
    }

    fn block_pixels(self) -> u64 {
        self.blocks.into_iter().flatten().map(pixels).sum()
    }

    pub(crate) fn draw_pixels(self) -> u64 {
        if !self.soft {
            return pixels(self.size);
        }
        let rounds = u64::from(DROP_SHADOW_BLUR_PASSES);
        (2 + 2 * rounds) * pixels(self.size) + rounds * self.block_pixels()
    }

    pub(crate) fn scratch_textures(self) -> u64 {
        if self.soft {
            2 + self.blocks.iter().flatten().count() as u64
        } else {
            0
        }
    }

    pub(crate) fn scratch_bytes(self) -> u64 {
        let masks = if self.soft {
            2 * pixels(self.size) + self.block_pixels()
        } else {
            0
        };
        4 * masks + u64::from(self.draws()) * CONTROL_BYTES
    }
}

#[derive(Default)]
pub(crate) struct DropShadowGpu {
    shift: OnceLock<DualTexturePass>,
    blocks: OnceLock<DualTexturePass>,
    axis: OnceLock<DualTexturePass>,
    finish: OnceLock<DualTexturePass>,
}

fn mask(device: &wgpu::Device, [width, height]: [u32; 2]) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("drop-shadow-coverage"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

impl DropShadowGpu {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: DropShadowGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) {
        let plan = ShadowPlan::new(
            grade,
            EffectFrameExtent::new(source.width(), source.height()),
        );
        let controls = grade.gpu_controls();
        let stages = |entry| {
            DualTexturePass::new(
                device,
                entry,
                SHADER,
                entry,
                wgpu::TextureFormat::R32Float,
                CONTROL_BYTES,
            )
        };
        let finish = self.finish.get_or_init(|| {
            DualTexturePass::new(
                device,
                "drop-shadow",
                SHADER,
                "fs_main",
                wgpu::TextureFormat::Rgba32Float,
                CONTROL_BYTES,
            )
        });
        if !plan.soft {
            finish.draw(
                device,
                encoder,
                source,
                source,
                destination,
                bytemuck::bytes_of(&controls),
            );
            return;
        }
        let a = mask(device, plan.size);
        let b = mask(device, plan.size);
        let blocks = plan.blocks.map(|dims| dims.map(|size| mask(device, size)));
        self.shift.get_or_init(|| stages("fs_shift")).draw(
            device,
            encoder,
            source,
            source,
            &a,
            bytemuck::bytes_of(&controls),
        );
        let axis = self.axis.get_or_init(|| stages("fs_axis"));
        for _ in 0..DROP_SHADOW_BLUR_PASSES {
            for (index, (input, output)) in [(&a, &b), (&b, &a)].into_iter().enumerate() {
                let mut pass = controls;
                let length = if blocks[index].is_some() {
                    BLOCK as f32
                } else {
                    1.
                };
                pass[2][3] = if index == 0 { length } else { -length };
                let bytes = bytemuck::bytes_of(&pass);
                if let Some(parts) = &blocks[index] {
                    self.blocks
                        .get_or_init(|| stages("fs_blocks"))
                        .draw(device, encoder, input, input, parts, bytes);
                }
                axis.draw(
                    device,
                    encoder,
                    input,
                    blocks[index].as_ref().unwrap_or(input),
                    output,
                    bytes,
                );
            }
        }
        finish.draw(
            device,
            encoder,
            source,
            &a,
            destination,
            bytemuck::bytes_of(&controls),
        );
    }
}
