//! A hierarchy of disjoint block sums. A truncated last block has no
//! padding, so no pass visits more input samples than its source contains.
use crate::{dual_texture_pass::DualTexturePass, gpu_command::GpuCommandEncoder};
use mondrian_effects::{EffectFrameExtent, MosaicGrade};
use std::sync::OnceLock;

const EDGE: u32 = 16;
const SHADER: &str = include_str!("mosaic.wgsl");
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
type Controls = [[f32; 4]; 2];
const CONTROL_BYTES: u64 = std::mem::size_of::<Controls>() as u64;

struct Reduction {
    extent: [u32; 2],
    controls: Controls,
}

fn area([w, h]: [u32; 2]) -> u64 {
    u64::from(w) * u64::from(h)
}

pub(crate) struct MosaicPlan {
    levels: Vec<Reduction>,
    size: [u32; 2],
}

impl MosaicPlan {
    pub(crate) fn new(grade: MosaicGrade, extent: EffectFrameExtent) -> Self {
        let size = [extent.width(), extent.height()];
        let mut levels = Vec::new();
        if !grade.sharp_colors() && !grade.is_identity() && !extent.is_empty() {
            let mut dims = size;
            let mut cell = [
                grade.horizontal().min(size[0]),
                grade.vertical().min(size[1]),
            ];
            loop {
                let tiles = cell.map(|v| v.div_ceil(EDGE));
                dims = [0, 1].map(|i| {
                    let full = dims[i] / cell[i];
                    let tail = dims[i] % cell[i];
                    full * tiles[i] + tail.div_ceil(EDGE)
                });
                levels.push(Reduction {
                    extent: dims,
                    controls: [
                        grade.gpu_controls(),
                        [
                            cell[0] as f32,
                            cell[1] as f32,
                            f32::from(levels.is_empty()),
                            EDGE as f32,
                        ],
                    ],
                });
                if tiles == [1, 1] {
                    break;
                }
                cell = tiles;
            }
        }
        Self { levels, size }
    }

    pub(crate) fn draws(&self) -> u32 {
        self.levels.len() as u32 + 1
    }

    fn reduced_pixels(&self) -> u64 {
        self.levels.iter().map(|level| area(level.extent)).sum()
    }

    pub(crate) fn scratch_bytes(&self) -> u64 {
        self.reduced_pixels() * 16 + u64::from(self.draws()) * CONTROL_BYTES
    }
    pub(crate) fn draw_pixels(&self) -> u64 {
        area(self.size) + self.reduced_pixels()
    }
}

#[derive(Default)]
pub(crate) struct MosaicGpu {
    reduce: OnceLock<DualTexturePass>,
    expand: OnceLock<DualTexturePass>,
}

impl MosaicGpu {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: MosaicGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) {
        let plan = MosaicPlan::new(
            grade,
            EffectFrameExtent::new(source.width(), source.height()),
        );
        let mut accumulator = None;
        for level in plan.levels {
            let [width, height] = level.extent;
            let output = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mosaic-block-sums"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let input = accumulator.as_ref().unwrap_or(source);
            self.reduce
                .get_or_init(|| {
                    DualTexturePass::new(
                        device,
                        "mosaic-reduce",
                        SHADER,
                        "fs_reduce",
                        FORMAT,
                        CONTROL_BYTES,
                    )
                })
                .draw(
                    device,
                    encoder,
                    input,
                    input,
                    &output,
                    bytemuck::bytes_of(&level.controls),
                );
            accumulator = Some(output);
        }
        let controls = [grade.gpu_controls(), [0.; 4]];
        self.expand
            .get_or_init(|| {
                DualTexturePass::new(
                    device,
                    "mosaic-expand",
                    SHADER,
                    "fs_main",
                    FORMAT,
                    CONTROL_BYTES,
                )
            })
            .draw(
                device,
                encoder,
                source,
                accumulator.as_ref().unwrap_or(source),
                destination,
                bytemuck::bytes_of(&controls),
            );
    }
}
