//! Device-resident source-cell projection and ordered disk compositing.
use super::{compute::ImageStages, EffectSpatialGpuError};
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{BallActionColoring, BallActionGrade, EffectFrameExtent};
use std::sync::OnceLock;

const TILE: u32 = 8;
type Controls = [[u32; 4]; 14];
const SHADER: &str = concat!(
    include_str!("../float_pair.wgsl"),
    "\n",
    include_str!("ball_action.wgsl")
);

pub(crate) struct BallActionPlan {
    size: [u32; 2],
    grid: [u32; 2],
    bins: [u32; 4],
    storage: [u64; 3],
}

impl BallActionPlan {
    pub(crate) fn new(grade: BallActionGrade, extent: EffectFrameExtent) -> Option<Self> {
        let size = [extent.width(), extent.height()];
        if extent.is_empty() {
            return None;
        }
        let pitch = grade.grid_spacing().max(1.0);
        let grid = size.map(|v| (f64::from(v) / pitch).ceil() as u32);
        let cells = grid[0].checked_mul(grid[1])?;
        let radius = pitch * grade.ball_size() / 200.0;
        let shifted = radius > 0.0 && (grade.scatter() != 0.0 || grade.displace() != 0.0);
        let twisted = radius > 0.0 && pitch > 1.0 && grade.twist_angle() != 0.0;
        // The paired angle reduction must retain the texture phase even
        // after multiplying the source-derived twist driver by many turns.
        if twisted && grade.twist_angle().abs() > 360.0 * 1_048_576.0 {
            return None;
        }
        // The first and last subpixel sample differ by 3/4 of a pixel.
        // Use a strictly larger bucket so each axis visits at most two.
        let footprint = (2.0 * radius + 0.75).floor() as u32 + 1;
        // Reserve a pixel of guard space at the implicit bucket boundary
        // so its integer classification does not depend on f32 division.
        let side = footprint + 1;
        // Avoid a single pathological GPU job. The estimate bounds the
        // number of potentially covered pixels across ALL disks including
        // overlaps, with a multiplier for the 4x4 smooth footprint.
        let taps = if pitch > 1.0 && grade.coloring() == BallActionColoring::Smooth {
            4
        } else {
            1
        };
        let work = size.into_iter().try_fold(u64::from(cells) * taps, |n, d| {
            n.checked_mul(u64::from(d.min(footprint)))
        })?;
        if radius > 0.0 && work > 1 << 27 {
            return None;
        }
        let (side, stride, heads, links) = if shifted {
            // Any center in one bucket originated inside this expanded
            // square. Thus even adversarial source colors cannot produce
            // more than this many contending insertions or traversal steps.
            let reach = f64::from(side) + 2.0 * (grade.scatter().abs() + grade.displace().abs());
            let span = (reach / pitch).ceil() as u32 + 1;
            if grid[0].min(span) * grid[1].min(span) > 2048 {
                return None;
            }
            let [stride, rows] = size.map(|v| v.div_ceil(side).saturating_add(2));
            (side, stride, stride.checked_mul(rows)?, cells)
        } else {
            (0, 0, 0, 0)
        };
        let end = heads.checked_add(links)?;
        let angles = if twisted { cells.checked_mul(2)? } else { 0 };
        let words = end.checked_add(angles)?;
        // Separate axes keep each binding below the common 128 MiB cap
        // even at unit pitch on a 4096x2160 raster. Unused bindings have
        // the minimum size of one element, independent of the frame size.
        let axis_bytes = 8 * u64::from(links.max(1));
        // The optional periodic UV lattice and dynamic cell projections
        // are mutually exclusive and occupy the same binding.
        let (_, lattice, _, orientations) = grade.gpu_texture_lattice();
        let uv_bytes = 32 * u64::from(orientations) * u64::from(lattice).pow(2);
        Some(Self {
            size,
            grid,
            bins: [side, stride, heads, if twisted { end } else { u32::MAX }],
            storage: [
                4 * u64::from(words.max(1)),
                axis_bytes.max(uv_bytes),
                axis_bytes,
            ],
        })
    }

    fn schedule(&self) -> impl Iterator<Item = (usize, [u32; 2])> {
        let project = self.bins[0] != 0 || self.bins[3] != u32::MAX;
        project
            .then_some((0, self.grid))
            .into_iter()
            .chain([(1, self.size)])
            .map(|(kernel, size)| (kernel, size.map(|v| v.div_ceil(TILE))))
    }
    pub(crate) fn dispatches(&self) -> u32 {
        self.schedule().count() as u32
    }
    pub(crate) fn draw_pixels(&self) -> u64 {
        self.schedule()
            .map(|(_, [x, y])| u64::from(x) * u64::from(y) * u64::from(TILE * TILE))
            .sum()
    }
    pub(crate) fn scratch_bytes(&self) -> u64 {
        self.storage.iter().sum::<u64>() + size_of::<Controls>() as u64
    }
    fn fits(&self, limits: &wgpu::Limits) -> bool {
        limits.max_compute_invocations_per_workgroup >= TILE * TILE
            && limits.max_compute_workgroup_size_x >= TILE
            && limits.max_compute_workgroup_size_y >= TILE
            && limits.max_storage_buffers_per_shader_stage >= 3
            && limits.max_storage_textures_per_shader_stage >= 1
            && self
                .storage
                .iter()
                .all(|&n| n <= limits.max_buffer_size.min(limits.max_storage_buffer_binding_size))
            && self.schedule().all(|(_, groups)| {
                groups.into_iter().all(|n| n <= limits.max_compute_workgroups_per_dimension)
            })
    }
    fn controls(&self, grade: BallActionGrade) -> Controls {
        let mut controls = [[0; 4]; 14];
        controls[..12].copy_from_slice(&grade.gpu_controls().map(|v| v.map(f32::to_bits)));
        let (start, lattice, period, _) = grade.gpu_texture_lattice();
        controls[6][3] = period;
        controls[10][2] = start as u32;
        controls[10][3] = lattice;
        controls[12] = [self.size[0], self.size[1], self.grid[0], self.grid[1]];
        controls[13] = self.bins;
        controls
    }
}

#[derive(Default)]
pub(super) struct BallActionGpu {
    kernels: OnceLock<ImageStages<Controls, 2, 3>>,
}

impl BallActionGpu {
    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        grade: BallActionGrade,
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
                "ball_action_texture",
            ));
        }
        let plan = BallActionPlan::new(
            grade,
            EffectFrameExtent::new(source.width(), source.height()),
        )
        .filter(|p| p.fits(&device.limits()))
        .ok_or(EffectSpatialGpuError::UnsupportedPass(
            "ball_action_device_budget",
        ))?;
        let kernels = self.kernels.get_or_init(|| {
            ImageStages::new(
                device,
                "mondrian.ball_action",
                SHADER,
                ["project_cells", "render_disks"],
                0,
            )
        });
        // Fresh, zero-initialized storage gives every bucket and link
        // its empty-list sentinel without a host copy or a reset kernel.
        let uv = grade
            .gpu_texture_coordinates(plan.size)
            .map_err(|_| EffectSpatialGpuError::UnsupportedPass("ball_action_lattice"))?;
        let buffers: [_; 3] = std::array::from_fn(|i| {
            if i == 1 && !uv.is_empty() {
                use wgpu::util::DeviceExt as _;
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mondrian.ball_action.local_uv"),
                    contents: bytemuck::cast_slice(&uv),
                    usage: wgpu::BufferUsages::STORAGE,
                })
            } else {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mondrian.ball_action.grid"),
                    size: plan.storage[i],
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                })
            }
        });
        let entries: [_; 3] = std::array::from_fn(|i| wgpu::BindGroupEntry {
            binding: 3 + i as u32,
            resource: buffers[i].as_entire_binding(),
        });
        let group = kernels.bind(
            device,
            &source.create_view(&Default::default()),
            &destination.create_view(&Default::default()),
            &plan.controls(grade),
            &entries,
        );
        for (stage, [x, y]) in plan.schedule() {
            kernels.dispatch(encoder, &group, stage, x, y);
        }
        Ok(())
    }
}
