//! Two compute dispatches; projection is evaluated against resident maps.
//! No per-card uploads, sorting readbacks or render attachments are required.
use crate::{
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_pass_gpu::{EffectSpatialGpuError, ImageStages},
};
use mondrian_effects::{
    card_dance::{CardDanceControls, CardDanceGrade, CardDriver, CardProjection, CARD_BYTES},
    EffectFrameExtent, EffectGpuSpatialPass, IDENTITY_AFFINE,
};

const TILE: u32 = 8;
type Controls = [[u32; 4]; 32];
const SHADER: &str = concat!(
    include_str!("float_pair.wgsl"),
    "\n",
    include_str!("card_dance.wgsl"),
    "\n",
    include_str!("surface_scene.wgsl"),
    "\n",
    include_str!("picture_sampling.wgsl"),
    "\n",
    include_str!("card_dance_project.wgsl"),
    "\n",
    include_str!("card_dance_resolve.wgsl")
);
type Error = EffectSpatialGpuError;

fn controls(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
    transforms: Option<[Option<[f32; 6]>; 3]>,
) -> Result<CardDanceControls, Error> {
    let EffectGpuSpatialPass::CardDance { grade, slots, sampling } = pass else {
        return Err(Error::UnsupportedPass(pass.name()));
    };
    let sampling = sampling.ok_or(Error::MissingImageSampling)?;
    if slots.len() != 3 {
        return Err(Error::MissingAuxiliaryInput);
    }
    let t =
        transforms.unwrap_or_else(|| std::array::from_fn(|i| slots[i].map(|_| IDENTITY_AFFINE)));
    let controls = grade.controls(extent, sampling, t)?;
    if !controls.identity() && !work_fits(grade, &controls, extent) {
        return Err(Error::UnsupportedPass("card_dance_work"));
    }
    Ok(controls)
}

// Depth peeling has quadratic worst-case cost when every face covers the
// same sample and every texel is translucent. Reject high-density grids,
// wide driver sweeps and large multi-layer footprints before recording.
fn work_fits(grade: &CardDanceGrade, c: &CardDanceControls, extent: EffectFrameExtent) -> bool {
    let p = grade.parameters();
    let cells = u64::from(c.cells());
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    let [nx, ny] = c.grid();
    if cells > 16_384 || cells > pixels.saturating_mul(4).max(256) {
        return false;
    }
    let mut span = [0.; 8];
    for (i, axis) in p.axes.iter().enumerate() {
        let has_map = match axis.driver {
            CardDriver::None => false,
            driver => c.uniform()[4][3] & (1 << ((driver as u32 - 1) / 5 + 1)) != 0,
        };
        let swing = if has_map { axis.multiplier } else { 0. };
        span[i] = axis.offset.abs().max((axis.offset + swing).abs());
    }
    let limit = |i: usize, n: u32| (span[i] + 2. * span[i - 6]).ceil().clamp(1., n as f32) as u64;
    let reach = limit(6, nx) * limit(7, ny);
    let camera = p.camera;
    let depth = if camera.projection == CardProjection::Orthographic {
        2.
    } else {
        (camera.distance.abs() - span[2] / ny as f32).max(0.02)
    };
    let zoom = (camera.focal_length / 35. / depth).max(1.);
    let overlap = ((reach as f32 * zoom * zoom).ceil() as u64).min(cells);
    let per_ray = overlap.saturating_mul(overlap);
    per_ray <= 65_536 && pixels.saturating_mul(per_ray) <= 1 << 29
}

fn sizes(c: &CardDanceControls) -> [u64; 2] {
    if c.identity() {
        [4, CARD_BYTES]
    } else {
        [
            u64::from(c.head_count()) * 4,
            u64::from(c.cells()) * CARD_BYTES,
        ]
    }
}

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, Error> {
    let c = controls(pass, extent, None)?;
    let [heads, cards] = sizes(&c);
    let bytes = size_of::<Controls>() as u64;
    let pixels = u64::from(extent.width()) * u64::from(extent.height());
    Ok(ResourcePlan {
        draws: if c.identity() { 1 } else { 2 },
        draw_pixels: if c.identity() {
            pixels
        } else {
            4 * pixels + u64::from(c.cells())
        },
        scratch_bytes: heads + cards + bytes,
        private_textures: 0,
        largest_buffer: heads.max(cards).max(bytes),
        largest_storage_binding: heads.max(cards),
    })
}

pub(crate) struct CardDanceGpu {
    stages: ImageStages<Controls, 2, 2>,
}
impl CardDanceGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self {
            stages: ImageStages::new(
                device,
                "mondrian.card_dance",
                SHADER,
                ["project_cards", "render_cards"],
                3,
            ),
        }
    }

    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), Error> {
        let MultiSourceJob { device, encoder, pass, primary, output, sources } = job;
        let size = [primary.width(), primary.height()];
        let extent = EffectFrameExtent::new(size[0], size[1]);
        let limits = device.limits();
        let budget = plan(pass, extent)?;
        let sources: &[_; 3] = sources.try_into().map_err(|_| Error::MissingAuxiliaryInput)?;
        let c = controls(pass, extent, Some(sources.map(|s| s.map(|r| r.transform))))?;
        let groups = |grid: [u32; 2]| grid.map(|n| n.div_ceil(TILE));
        if !budget.fits(&limits)
            || budget.working_bytes(extent)
                > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || limits.max_compute_invocations_per_workgroup < TILE * TILE
            || limits.max_compute_workgroup_size_x < TILE
            || limits.max_compute_workgroup_size_y < TILE
            || limits.max_storage_buffers_per_shader_stage < 2
            || limits.max_sampled_textures_per_shader_stage < 4
            || limits.max_storage_textures_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || groups(size)
                .into_iter()
                .chain(groups(c.grid()))
                .any(|n| n > limits.max_compute_workgroups_per_dimension)
            || primary == output
            || primary.size() != output.size()
            || primary.format() != wgpu::TextureFormat::Rgba32Float
            || output.format() != primary.format()
            || !primary.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !output.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
            || sources.iter().flatten().any(|s| s.texture == output)
        {
            return Err(Error::UnsupportedPass("card_dance_device"));
        }
        let buffers = sizes(&c).map(|n| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mondrian.card_dance.workspace"),
                size: n,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        });
        let views = sources
            .map(|source| source.map_or(primary, |s| s.texture).create_view(&Default::default()));
        let extra: [_; 5] = std::array::from_fn(|i| wgpu::BindGroupEntry {
            binding: 3 + i as u32,
            resource: if i < 2 {
                buffers[i].as_entire_binding()
            } else {
                wgpu::BindingResource::TextureView(&views[i - 2])
            },
        });
        let group = self.stages.bind(
            device,
            &primary.create_view(&Default::default()),
            &output.create_view(&Default::default()),
            c.uniform(),
            &extra,
        );
        if !c.identity() {
            let [x, y] = groups(c.grid());
            self.stages.dispatch(encoder, &group, 0, x, y);
        }
        let [x, y] = groups(size);
        self.stages.dispatch(encoder, &group, 1, x, y);
        Ok(())
    }
}
