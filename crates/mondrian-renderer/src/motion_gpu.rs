//! Device motion filters. Each pair is consumed before the workspace and
//! field are reused. The ping-pong accumulator lives only for this operation.
use crate::{
    dense_flow_gpu::{DenseFlowGpu, DevicePlan},
    gpu_command::GpuCommandEncoder,
};
use mondrian_effects::{motion_blur::SAMPLES_PER_PASS, motion_window::MotionFilter};
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

const LABEL: &str = "mondrian.motion-window";
type Controls = [[u32; 4]; 9];
const _: () = assert!(SAMPLES_PER_PASS == 16);
// The common shutter shader still has a MotionField binding for linear
// segments. It accesses neither the header nor the nodes on those segments.
const UNUSED_FIELD_BYTES: u64 = crate::dense_flow_gpu::MIN_FIELD_BYTES;

pub(crate) struct Plan {
    flow: Option<DevicePlan>,
    linear: bool,
    passes: usize,
    pub(crate) bytes: u64,
    pub(crate) textures: u64,
}
impl Plan {
    pub(crate) fn new(
        extent: [u32; 2],
        grade: MotionFilter<'_>,
        limits: &wgpu::Limits,
    ) -> Option<Self> {
        let analysis = grade.flow_plan(extent).ok()?;
        let flow = if grade.uses_flow() {
            Some(DevicePlan::new(&analysis, limits)?)
        } else {
            None
        };
        let linear = grade.pairs().any(|s| !grade.needs_flow(&s));
        let longest = extent[0].max(extent[1]);
        if limits.max_bind_groups < 1
            || limits.max_compute_workgroup_size_x < 8
            || limits.max_compute_workgroup_size_y < 8
            || limits.max_compute_invocations_per_workgroup < 64
            || limits.max_compute_workgroups_per_dimension < longest.div_ceil(8)
            || limits.max_texture_dimension_2d < longest
            || limits.max_buffer_size < UNUSED_FIELD_BYTES.max(size_of::<Controls>() as u64)
            || limits.max_bindings_per_bind_group < 12
            || limits.max_storage_buffers_per_shader_stage < 2
            || limits.max_uniform_buffers_per_shader_stage < 1
            || limits.max_uniform_buffer_binding_size < size_of::<Controls>() as u64
            || limits.max_storage_buffer_binding_size < UNUSED_FIELD_BYTES
            || limits.max_sampled_textures_per_shader_stage < 8
            || limits.max_storage_textures_per_shader_stage < 1
        {
            return None;
        }
        let passes = grade
            .pairs()
            .map(|s| {
                if grade.needs_flow(&s) {
                    s.phases.len().div_ceil(SAMPLES_PER_PASS).max(1)
                } else {
                    1
                }
            })
            .sum::<usize>();
        if passes == 0 {
            return None;
        }
        let textures = u64::from(passes > 1);
        let bytes = flow.as_ref().map_or(0, |p| p.budget.scratch_bytes + p.budget.field_bytes)
            + u64::from(linear) * UNUSED_FIELD_BYTES
            + 4
            + size_of::<Controls>() as u64 * passes as u64
            + textures * u64::from(extent[0]) * u64::from(extent[1]) * 16;
        Some(Self { flow, linear, passes, bytes, textures })
    }
}

pub(crate) struct Window<'a> {
    pub(crate) frames: &'a [&'a wgpu::Texture],
    pub(crate) output: &'a wgpu::Texture,
    pub(crate) grade: MotionFilter<'a>,
}

#[derive(Default)]
pub(crate) struct MotionGpu {
    flow: DenseFlowGpu,
    blur: OnceLock<wgpu::ComputePipeline>,
    deblur: OnceLock<wgpu::ComputePipeline>,
}

fn pipeline(device: &wgpu::Device, entry: &'static str) -> wgpu::ComputePipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(LABEL),
        source: wgpu::ShaderSource::Wgsl(
            concat!(
                include_str!("spatial_pass_gpu/rounded_f32.wgsl"),
                include_str!("dense_flow_gpu/shared.wgsl"),
                include_str!("dense_flow_gpu/warp.wgsl"),
                include_str!("motion_window.wgsl"),
                include_str!("motion_blur.wgsl"),
                include_str!("motion_deblur.wgsl"),
            )
            .into(),
        ),
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(LABEL),
        layout: None,
        module: &shader,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

impl MotionGpu {
    pub(crate) fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        window: Window<'_>,
        stop: impl Fn() -> bool,
    ) -> Option<()> {
        let Window { frames, output, grade } = window;
        if frames.len() != grade.input_count()
            || frames.contains(&output)
            || output.format() != wgpu::TextureFormat::Rgba32Float
            || !output.usage().contains(
                wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            )
            || stop()
        {
            return None;
        }
        let size = output.size();
        let plan = Plan::new([size.width, size.height], grade, &device.limits())?;
        let pipe = match grade {
            MotionFilter::Blur(_) | MotionFilter::Interpolate(_) => {
                self.blur.get_or_init(|| pipeline(device, "integrate_shutter"))
            }
            MotionFilter::Deblur(_) => {
                self.deblur.get_or_init(|| pipeline(device, "reconstruct_detail"))
            }
        };
        let layout = pipe.get_bind_group_layout(0);
        if frames.iter().any(|f| {
            f.size() != size
                || f.format() != output.format()
                || !f.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        }) {
            return None;
        }
        let mut ws = match &plan.flow {
            Some(flow) => Some(flow.workspace(device, grade.luma())?),
            None => None,
        };
        let unused = plan.linear.then(|| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(LABEL),
                size: UNUSED_FIELD_BYTES,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        });
        let mut field = None;
        let scratch = (plan.passes > 1).then(|| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(LABEL),
                size,
                dimension: wgpu::TextureDimension::D2,
                sample_count: 1,
                mip_level_count: 1,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                view_formats: &[],
            })
        });
        let barrier = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(LABEL),
            contents: &[0; 4],
            usage: wgpu::BufferUsages::STORAGE,
        });
        let views = frames.iter().map(|f| f.create_view(&Default::default())).collect::<Vec<_>>();
        let center = &views[grade.picture_index(grade.window().current())];
        let dst = output.create_view(&Default::default());
        let temp = scratch.map(|s| s.create_view(&Default::default()));
        let mut previous = center;
        let mut pass_index = 0;
        let mask_luma = grade.mask_luma().map(f32::to_bits);
        for segment in grade.pairs() {
            if stop() {
                return None;
            }
            let pair = [frames[segment.from], frames[segment.to]];
            let motion = grade.needs_flow(&segment);
            let current = if motion {
                field = Some(self.flow.record(
                    device,
                    encoder,
                    ws.as_mut()?,
                    pair,
                    field.take(),
                    &stop,
                )?);
                &field.as_ref()?.buffer
            } else {
                unused.as_ref()?
            };
            let phases = if motion { segment.phases } else { &[] };
            for start in (0..phases.len().max(1)).step_by(SAMPLES_PER_PASS) {
                if stop() {
                    return None;
                }
                let batch = &phases[start..(start + SAMPLES_PER_PASS).min(phases.len())];
                let remaining = plan.passes - pass_index;
                let next = if remaining % 2 == 1 {
                    &dst
                } else {
                    temp.as_ref()?
                };
                let mut data = Controls::default();
                data[6..8].copy_from_slice(&grade.projection_controls([size.width, size.height]));
                data[8][..3].copy_from_slice(&mask_luma);
                data[0] = [
                    batch.len() as u32,
                    1 << u32::from(segment.from < segment.to),
                    u32::from(pass_index == 0),
                    u32::from(remaining == 1),
                ];
                let [r, g, b] = grade.luma().map(f32::to_bits);
                match grade {
                    MotionFilter::Blur(_) | MotionFilter::Interpolate(_) => {
                        let samples = match grade {
                            MotionFilter::Blur(shutter) => shutter.samples(),
                            MotionFilter::Interpolate(retime) => {
                                data[0][1] = if motion { 4 } else { 8 };
                                retime.samples()
                            }
                            MotionFilter::Deblur(_) => unreachable!(),
                        };
                        data[1] = [r, g, b, (samples as f32).to_bits()];
                        for (i, t) in batch.iter().enumerate() {
                            data[2 + i / 4][i % 4] = t.to_bits();
                        }
                        if !motion {
                            let [a, b] = segment.linear_weights(false);
                            data[2] = [a.to_bits(), b.to_bits(), 0, 0];
                        }
                    }
                    MotionFilter::Deblur(d) => {
                        data[0][0] = d.axes();
                        data[1] = [r, g, b, d.gain().to_bits()];
                        let [contrast, fit] = d.thresholds();
                        data[2] = [
                            contrast.to_bits(),
                            fit.to_bits(),
                            segment.decay.to_bits(),
                            0,
                        ];
                    }
                }
                data[7][3] |= grade.mask_code() << 8;
                let controls = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(LABEL),
                    contents: bytemuck::bytes_of(&data),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
                let view = wgpu::BindingResource::TextureView;
                let bindings = [
                    entry(0, view(center)),
                    entry(1, view(&views[grade.picture_index(segment.from)])),
                    entry(2, view(&views[grade.picture_index(segment.to)])),
                    entry(3, view(previous)),
                    entry(4, view(next)),
                    entry(5, current.as_entire_binding()),
                    entry(6, barrier.as_entire_binding()),
                    entry(7, controls.as_entire_binding()),
                    entry(8, view(&views[segment.from])),
                    entry(9, view(&views[segment.to])),
                    entry(
                        10,
                        view(&views[grade.mask_index(segment.from).unwrap_or(segment.from)]),
                    ),
                    entry(
                        11,
                        view(&views[grade.mask_index(segment.to).unwrap_or(segment.to)]),
                    ),
                ];
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(LABEL),
                    layout: &layout,
                    entries: if matches!(grade, MotionFilter::Deblur(_)) {
                        &bindings[..8]
                    } else {
                        &bindings
                    },
                });
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some(LABEL),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(size.width.div_ceil(8), size.height.div_ceil(8), 1);
                previous = next;
                pass_index += 1;
            }
        }
        Some(())
    }
}
