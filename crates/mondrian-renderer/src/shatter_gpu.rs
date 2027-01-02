//! Deterministic multi-source fracture. Topology and automation are
//! immutable uploads. Labels, centroids, projection and visibility stay
//! resident on the device throughout one command stream.
use crate::{
    multi_source_gpu::{MultiSourceJob, ResourcePlan},
    spatial_pass_gpu::{EffectSpatialGpuError as Error, ImageStages},
};
use mondrian_effects::{
    shatter::{ShatterControls, BODY_BYTES, GROUP_BYTES},
    EffectFrameExtent, EffectGpuSpatialPass, ShatterGrade, IDENTITY_AFFINE,
};
use wgpu::util::DeviceExt;

type Controls = [[u32; 4]; 32];
const SHADER: &str = concat!(
    include_str!("float_pair.wgsl"),
    "\n",
    include_str!("shatter.wgsl"),
    "\n",
    include_str!("picture_sampling.wgsl"),
    "\n",
    include_str!("surface_scene.wgsl"),
    "\n",
    include_str!("shatter_resolve.wgsl"),
);

fn controls(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
    transforms: Option<[Option<[f32; 6]>; 5]>,
) -> Result<(&ShatterGrade, ShatterControls), Error> {
    let EffectGpuSpatialPass::Shatter { grade, slots, sampling } = pass else {
        return Err(Error::UnsupportedPass(pass.name()));
    };
    if slots.len() != 5 {
        return Err(Error::MissingAuxiliaryInput);
    }
    let t =
        transforms.unwrap_or_else(|| std::array::from_fn(|i| slots[i].map(|_| IDENTITY_AFFINE)));
    let c = grade.controls(extent, sampling.ok_or(Error::MissingImageSampling)?, t)?;
    Ok((grade, c))
}

fn storage(grade: &ShatterGrade, c: ShatterControls) -> [u64; 5] {
    // Even a pass-through binds the minimal legal struct size for each
    // runtime array. No partition or event data is uploaded on that path.
    if c.direct() {
        return [4, 80, BODY_BYTES, GROUP_BYTES, 64];
    }
    let n = grade.tiles().len() as u64;
    [
        u64::from(c.head_count()) * 4,
        std::mem::size_of_val(grade.tiles()) as u64,
        n * BODY_BYTES,
        GROUP_BYTES
            * if grade.custom() && grade.frozen_releases().is_none() {
                n
            } else {
                1
            },
        std::mem::size_of_val(grade.device_events()) as u64,
    ]
}

fn resources(
    grade: &ShatterGrade,
    c: ShatterControls,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, Error> {
    let [width, height] = [extent.width(), extent.height()];
    let pixels = u64::from(width) * u64::from(height);
    let cells = grade.tiles().len() as u64;
    let probes = if grade.frozen_releases().is_some() {
        cells
    } else {
        cells * grade.history().len() as u64
    };
    if !c.direct() {
        // The final front-to-back ray may need another traversal per
        // translucent layer. Limit both bin density and projected reach.
        let p = grade.settings();
        let ortho =
            p.camera.projection == mondrian_effects::card_field::CardProjection::Orthographic;
        let distance = if ortho {
            2.
        } else {
            p.camera.distance.abs().max(0.02)
        };
        let zoom = (p.camera.focal_length / 35. / distance).max(1.);
        let reach = (zoom * zoom * (1. + p.extrusion * (cells as f32).sqrt())).ceil() as u64;
        let layers = reach.min(cells);
        let work = layers.saturating_mul(layers).saturating_mul(pixels);
        if cells > 65_536
            || cells > pixels.saturating_mul(4).max(256)
            || probes > 1 << 24
            || work > 1 << 30
        {
            return Err(Error::UnsupportedPass("shatter_work"));
        }
    }
    let draws = if c.direct() {
        1
    } else if grade.custom() && grade.frozen_releases().is_none() {
        5
    } else {
        2
    };
    let sizes = storage(grade, c);
    let largest = sizes.into_iter().max().unwrap();
    let uniform = size_of::<Controls>() as u64;
    Ok(ResourcePlan {
        draws,
        draw_pixels: if c.direct() {
            pixels
        } else {
            4 * pixels + probes + cells * u64::from(draws - 2)
        },
        scratch_bytes: sizes.into_iter().sum::<u64>() + uniform,
        private_textures: 0,
        largest_buffer: largest.max(uniform),
        largest_storage_binding: largest,
    })
}

pub(crate) fn plan(
    pass: &EffectGpuSpatialPass,
    extent: EffectFrameExtent,
) -> Result<ResourcePlan, Error> {
    let (grade, c) = controls(pass, extent, None)?;
    resources(grade, c, extent)
}

pub(crate) struct ShatterGpu {
    stages: ImageStages<Controls, 5, 5>,
}
impl ShatterGpu {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        Self {
            stages: ImageStages::new(
                device,
                "mondrian.shatter",
                SHADER,
                [
                    "classify",
                    "connect_cells",
                    "centroid",
                    "project_pieces",
                    "render_pieces",
                ],
                5,
            ),
        }
    }
    pub(crate) fn record(&self, job: MultiSourceJob<'_>) -> Result<(), Error> {
        let MultiSourceJob { device, encoder, pass, primary, output, sources } = job;
        let sources: &[_; 5] = sources.try_into().map_err(|_| Error::MissingAuxiliaryInput)?;
        let extent = EffectFrameExtent::new(primary.width(), primary.height());
        let (grade, c) = controls(pass, extent, Some(sources.map(|s| s.map(|v| v.transform))))?;
        let limits = device.limits();
        let budget = resources(grade, c, extent)?;
        let groups = (grade.tiles().len() as u32).div_ceil(64);
        let [x, y] = [primary.width(), primary.height()].map(|n| n.div_ceil(8));
        let image = |t: &wgpu::Texture| {
            t.dimension() == wgpu::TextureDimension::D2
                && t.sample_count() == 1
                && t.depth_or_array_layers() == 1
                && t.mip_level_count() == 1
        };
        if !budget.fits(&limits)
            || budget.working_bytes(extent)
                > crate::spatial_driver::GPU_SPATIAL_SCRATCH_BUDGET_BYTES
            || groups.max(x).max(y) > limits.max_compute_workgroups_per_dimension
            || primary == output
            || !image(primary)
            || !image(output)
            || !primary.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
            || !output.usage().contains(wgpu::TextureUsages::STORAGE_BINDING)
            || sources.iter().flatten().any(|s| s.texture == output || !image(s.texture))
        {
            return Err(Error::UnsupportedPass("shatter_device"));
        }
        let workspace = |n| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mondrian.shatter.workspace"),
                size: n,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        let upload = |data: &[u8], n| {
            if c.direct() {
                workspace(n)
            } else {
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mondrian.shatter.packet"),
                    contents: data,
                    usage: wgpu::BufferUsages::STORAGE,
                })
            }
        };
        let [bins, tiles, bodies, labels, events] = storage(grade, c);
        let buffers = [
            workspace(bins),
            upload(bytemuck::cast_slice(grade.tiles()), tiles),
            workspace(bodies),
            workspace(labels),
            upload(bytemuck::cast_slice(grade.device_events()), events),
        ];
        let views =
            sources.map(|s| s.map_or(primary, |s| s.texture).create_view(&Default::default()));
        let extra: [_; 10] = std::array::from_fn(|i| wgpu::BindGroupEntry {
            binding: 3 + i as u32,
            resource: if i < 5 {
                buffers[i].as_entire_binding()
            } else {
                wgpu::BindingResource::TextureView(&views[i - 5])
            },
        });
        let group = self.stages.bind(
            device,
            &primary.create_view(&Default::default()),
            &output.create_view(&Default::default()),
            c.uniform(),
            &extra,
        );
        if !c.direct() {
            if grade.custom() && grade.frozen_releases().is_none() {
                for stage in 0..3 {
                    self.stages.dispatch(encoder, &group, stage, groups, 1);
                }
            }
            self.stages.dispatch(encoder, &group, 3, groups, 1);
        }
        self.stages.dispatch(encoder, &group, 4, x, y);
        Ok(())
    }
}

pub(crate) fn supported(limits: &wgpu::Limits) -> bool {
    limits.max_compute_invocations_per_workgroup >= 64
        && limits.max_compute_workgroup_size_x >= 64
        && limits.max_compute_workgroup_size_y >= 8
        && limits.max_storage_buffers_per_shader_stage >= 5
        && limits.max_sampled_textures_per_shader_stage >= 6
        && limits.max_storage_textures_per_shader_stage >= 1
        && limits.max_uniform_buffer_binding_size >= size_of::<Controls>() as u64
        && limits.max_bindings_per_bind_group >= 13
}
