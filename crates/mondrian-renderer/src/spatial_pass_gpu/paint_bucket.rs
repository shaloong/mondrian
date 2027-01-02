//! GPU-only region labelling and flood selection. Each reduction level
//! touches only the new seams between already connected child tiles.
use super::{compute::ScratchImageCompute, EffectSpatialGpuError};
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{paint_bucket_core_blend_mode, EffectFrameExtent, PaintBucketGrade};
use std::sync::OnceLock;

const TILE: u32 = 8;
type Controls = [[u32; 4]; 25];
const SHADER: &str = concat!(
    include_str!("../blend_rgb.wgsl"),
    "\n",
    include_str!("rounded_f32.wgsl"),
    "\n",
    include_str!("paint_bucket.wgsl")
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    Label,
    Join,
    Resolve,
    Horizontal,
    Finish,
}

pub(crate) struct PaintBucketPlan {
    seed: Option<u32>,
    size: [u32; 2],
    connected: bool,
    shape: bool,
    separable: bool,
}

impl PaintBucketPlan {
    pub(crate) fn new(grade: PaintBucketGrade, extent: EffectFrameExtent) -> Option<Self> {
        let size = [extent.width(), extent.height()];
        // The top bit distinguishes a root rank from an address. Two
        // contiguous work planes also need to fit in a u32 address space.
        if extent.is_empty() || size[0].checked_mul(size[1])? >= 1 << 31 {
            return None;
        }
        let seed = grade.seed_index(size[0], size[1]);
        let connected = seed.is_some() && !grade.has_global_selection();
        let shape = seed.is_some() && grade.stroke_radius() != 0;
        let separable = shape && grade.stroke() != 1;
        Some(Self { seed, size, connected, shape, separable })
    }

    // Use a single command schedule for dispatch and resource estimates.
    // Every merge halves the number of tiles in both dimensions.
    fn schedule(&self) -> impl Iterator<Item = (Stage, [u32; 2])> {
        let grid = self.size.map(|x| x.div_ceil(TILE));
        let reductions = std::iter::successors(self.connected.then_some(grid), |&g| {
            (g != [1, 1]).then(|| g.map(|n| n.div_ceil(2)))
        })
        .enumerate()
        .map(|(level, groups)| {
            (
                if level == 0 {
                    Stage::Label
                } else {
                    Stage::Join
                },
                groups,
            )
        });
        reductions
            .chain(self.shape.then_some((Stage::Resolve, grid)))
            .chain(self.separable.then_some((Stage::Horizontal, grid)))
            .chain([(Stage::Finish, grid)])
    }

    pub(crate) fn dispatches(&self) -> u32 {
        self.schedule().count() as u32
    }

    pub(crate) fn draw_pixels(&self) -> u64 {
        self.schedule()
            .map(|(_, [x, y])| u64::from(x) * u64::from(y) * u64::from(TILE * TILE))
            .sum()
    }

    fn storage_bytes(&self) -> u64 {
        // Recycle the labels for horizontal output after resolve. A
        // one-word binding satisfies the layout on a direct preview pass.
        let planes = u64::from(self.connected || self.separable) + u64::from(self.shape);
        (planes * u64::from(self.size[0]) * u64::from(self.size[1])).max(1) * 4
    }

    pub(crate) fn scratch_bytes(&self) -> u64 {
        self.storage_bytes() + size_of::<Controls>() as u64
    }

    fn fits(&self, limits: &wgpu::Limits) -> bool {
        limits.max_compute_invocations_per_workgroup >= TILE * TILE
            && limits.max_compute_workgroup_size_x >= TILE
            && limits.max_compute_workgroup_size_y >= TILE
            && limits.max_compute_workgroup_storage_size >= TILE * TILE * 4
            && limits.max_storage_buffers_per_shader_stage >= 1
            && limits.max_storage_textures_per_shader_stage >= 1
            && self.storage_bytes()
                <= limits.max_buffer_size.min(limits.max_storage_buffer_binding_size)
            && self
                .size
                .iter()
                .all(|v| v.div_ceil(TILE) <= limits.max_compute_workgroups_per_dimension)
    }
}

#[derive(Default)]
pub(super) struct PaintBucketGpu {
    kernels: OnceLock<ScratchImageCompute<Controls, 5>>,
}

impl PaintBucketGpu {
    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: PaintBucketGrade,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
    ) -> Result<(), EffectSpatialGpuError> {
        let format = wgpu::TextureFormat::Rgba32Float;
        if source == destination
            || source.size() != destination.size()
            || source.format() != format
            || destination.format() != format
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !destination.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "paint_bucket_texture",
            ));
        }
        let plan = PaintBucketPlan::new(
            grade,
            EffectFrameExtent::new(source.width(), source.height()),
        )
        .filter(|p| p.fits(&device.limits()))
        .ok_or(EffectSpatialGpuError::UnsupportedPass(
            "paint_bucket_device_budget",
        ))?;
        let blend_id = paint_bucket_core_blend_mode(grade.blend_mode())
            .map_or(0, crate::gpu_compositor::gpu_blend_mode_id);
        let controls = grade.gpu_controls(plan.seed, blend_id);
        let kernels = self.kernels.get_or_init(|| {
            ScratchImageCompute::new(
                device,
                "mondrian.paint_bucket",
                SHADER,
                [
                    "label_tiles",
                    "join_tiles",
                    "resolve_mask",
                    "horizontal",
                    "finish",
                ],
            )
        });
        let scratch = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mondrian.paint_bucket.components"),
            size: plan.storage_bytes(),
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let group = kernels.bind(
            device,
            [&source.create_view(&Default::default())],
            &destination.create_view(&Default::default()),
            &controls,
            &scratch,
        );
        for (stage, [x, y]) in plan.schedule() {
            kernels.dispatch(encoder, &group, stage as usize, x, y);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_bucket_merge_grid_identifies_every_power_of_two_span() {
        let grade =
            PaintBucketGrade::new([0., 0.], 1, 0., 0., 2, 0., 0., [1.; 4], 100., 2).unwrap();
        for size in 1u32..=16_384 {
            let plan = PaintBucketPlan::new(grade, EffectFrameExtent::new(size, 1)).unwrap();
            let mut side = TILE;
            for (stage, [x, y]) in plan.schedule() {
                if stage != Stage::Join {
                    continue;
                }
                side *= 2;
                let from_grid = 1u32 << (32 - ((size - 1) / x.max(y)).leading_zeros());
                assert_eq!(side, from_grid);
            }
            assert_eq!(side, size.next_power_of_two().max(TILE));
        }
    }

    #[test]
    fn paint_bucket_checks_rank_addresses_and_storage_binding_limits() {
        let grade = PaintBucketGrade::default();
        for (w, h) in [(0, 1), (1, 0), (65536, 32768), (65536, 65536)] {
            assert!(PaintBucketPlan::new(grade, EffectFrameExtent::new(w, h)).is_none());
        }
        let plan = PaintBucketPlan::new(grade, EffectFrameExtent::new(4096, 2160)).unwrap();
        let mut limits = wgpu::Limits::default();
        assert!(plan.fits(&limits));
        limits.max_storage_buffer_binding_size = plan.storage_bytes() - 1;
        assert!(!plan.fits(&limits));
        limits.max_storage_buffer_binding_size = plan.storage_bytes();
        assert!(plan.fits(&limits));
    }
}
