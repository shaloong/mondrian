//! A separable box filter needs only a destination and, for more than one
//! pass, a single intermediate plane. Render short windows directly and
//! distribute long windows over the lanes of a compute workgroup.
use super::{
    BoxKernel, EffectGpuSpatialPass, EffectSpatialGpu, EffectSpatialGpuError, Kernel,
    SpatialPassUniform,
};
use crate::gpu_command::GpuCommandEncoder;
use mondrian_effects::{BoxBlurDirection, EffectFrameExtent};
use wgpu::util::DeviceExt as _;

const GROUP: u32 = 128;
const MIN_WIDE_RADIUS: u32 = GROUP / 2;
const LABEL: Option<&str> = Some("mondrian.effect-spatial.box-blur");

#[derive(Clone, Copy)]
pub(crate) struct BoxBlurPlan {
    kernel: BoxKernel,
    direction: BoxBlurDirection,
    repeat: bool,
    draws: u32,
}

impl BoxBlurPlan {
    pub(crate) fn new(pass: &EffectGpuSpatialPass) -> Result<Self, EffectSpatialGpuError> {
        let EffectGpuSpatialPass::BoxBlur { radius, iterations, direction, repeat_edge_pixels } =
            *pass
        else {
            return Err(EffectSpatialGpuError::UnsupportedPass(pass.name()));
        };
        if !(0.0..=mondrian_effects::BOX_BLUR_AUTHOR_MAX_RADIUS_PIXELS).contains(&radius)
            || i64::from(iterations) > mondrian_effects::box_blur::BOX_BLUR_AUTHOR_MAX_ITERATIONS
        {
            return Err(EffectSpatialGpuError::UnsupportedPass(
                "box_blur_parameters",
            ));
        }
        let kernel = BoxKernel::new(if radius <= f32::EPSILON { 0. } else { radius });
        let axes = u32::from(direction.blurs_horizontal()) + u32::from(direction.blurs_vertical());
        let draws = if radius <= f32::EPSILON {
            1
        } else {
            axes * iterations.max(1)
        };
        Ok(Self {
            kernel,
            direction,
            repeat: repeat_edge_pixels,
            draws,
        })
    }
    pub(crate) fn axial(plan: mondrian_effects::DirectionalBlurPlan) -> Option<Self> {
        let (direction, kernel) = plan.axial_kernel()?;
        Some(Self { kernel, direction, repeat: true, draws: 1 })
    }

    pub(crate) fn for_pass(
        pass: &EffectGpuSpatialPass,
    ) -> Result<Option<Self>, EffectSpatialGpuError> {
        match *pass {
            EffectGpuSpatialPass::BoxBlur { .. } => Self::new(pass).map(Some),
            EffectGpuSpatialPass::DirectionalBlur { length, direction_degrees } => {
                let plan = mondrian_effects::DirectionalBlurPlan::new(length, direction_degrees)
                    .ok_or(EffectSpatialGpuError::UnsupportedPass("directional_blur"))?;
                Ok(Self::axial(plan))
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn draws(self) -> u32 {
        self.draws
    }
    pub(crate) fn planes(self) -> u32 {
        self.draws.min(2)
    }

    pub(crate) fn wide_window(radius: f32) -> bool {
        radius >= MIN_WIDE_RADIUS as f32
    }
    fn compute(self) -> bool {
        self.kernel.whole_radius() >= MIN_WIDE_RADIUS
    }

    pub(crate) fn additional_usage(self) -> wgpu::TextureUsages {
        if self.compute() {
            wgpu::TextureUsages::STORAGE_BINDING
        } else {
            wgpu::TextureUsages::empty()
        }
    }

    pub(crate) fn scratch_bytes(self, extent: EffectFrameExtent) -> u64 {
        let intermediate = if self.draws > 1 {
            u64::from(extent.width()) * u64::from(extent.height()) * 16
        } else {
            0
        };
        let uniform = if self.compute() {
            std::mem::size_of::<AxisUniform>() as u64
        } else {
            EffectSpatialGpu::SPATIAL_UNIFORM_BYTES
        };
        intermediate + u64::from(self.draws.min(4)) * uniform
    }

    fn vertical(self, i: u32) -> bool {
        match self.direction {
            BoxBlurDirection::Vertical => true,
            BoxBlurDirection::Horizontal => false,
            BoxBlurDirection::HorizontalAndVertical => i % 2 == 1,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct AxisUniform {
    length: u32,
    vertical: u32,
    radius: u32,
    repeat_edge: u32,
    fraction: f32,
    normalization: f32,
    coverage: u32,
    outer: f32,
}

pub(super) struct WideBox {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl WideBox {
    fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: LABEL,
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
                entry(
                    2,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<AxisUniform>() as u64
                        ),
                    },
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: LABEL,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: LABEL,
            source: wgpu::ShaderSource::Wgsl(include_str!("box_blur.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: LABEL,
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("blur"),
            compilation_options: Default::default(),
            cache: None,
        });
        Self { layout, pipeline }
    }
}

impl EffectSpatialGpu {
    pub(crate) fn record_box_blur(
        &self,
        device: &wgpu::Device,
        encoder: &mut dyn GpuCommandEncoder,
        plan: BoxBlurPlan,
        source: &wgpu::Texture,
        destination: &wgpu::Texture,
        intermediate: Option<&wgpu::Texture>,
    ) -> Result<(), EffectSpatialGpuError> {
        let width = source.width();
        let height = source.height();
        let scratch = if plan.draws > 1 {
            intermediate.ok_or(EffectSpatialGpuError::UnsupportedPass(
                "box_blur_scratch_geometry",
            ))?
        } else {
            destination
        };
        let outputs = [destination, scratch];
        if outputs
            .iter()
            .any(|t| t.size() != source.size() || !t.usage().contains(plan.additional_usage()))
        {
            return Err(EffectSpatialGpuError::UnsupportedPass("box_blur_output"));
        }
        let views = outputs.map(|t| t.create_view(&Default::default()));
        let input = source.create_view(&Default::default());
        let wide = plan.compute().then(|| self.wide_box.get_or_init(|| WideBox::new(device)));
        let kernel = plan.kernel;
        // First/last have unique coverage flags. Inside the loop, the
        // read/write views and the axis repeat with period two.
        let mut groups: [Option<wgpu::BindGroup>; 4] = Default::default();
        for i in 0..plan.draws {
            let first = i == 0;
            let last = i + 1 == plan.draws;
            let vertical = plan.vertical(i);
            let (length, lines) = if vertical {
                (height, width)
            } else {
                (width, height)
            };
            let dst = ((plan.draws - 1 - i) % 2) as usize;
            let output = &views[dst];
            let read = if first { &input } else { &views[1 - dst] };
            let slot = if first {
                0
            } else if last {
                1
            } else {
                2 + dst
            };
            let group = groups[slot].get_or_insert_with(|| {
                let uniform = |contents: &[u8]| {
                    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: LABEL,
                        contents,
                        usage: wgpu::BufferUsages::UNIFORM,
                    })
                };
                let src = wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(read),
                };
                if let Some(wide) = wide {
                    let buffer = uniform(bytemuck::bytes_of(&AxisUniform {
                        length,
                        vertical: vertical.into(),
                        radius: kernel.whole_radius(),
                        repeat_edge: plan.repeat.into(),
                        fraction: kernel.fraction(),
                        normalization: kernel.normalization(),
                        coverage: u32::from(first) | (u32::from(last) << 1),
                        outer: kernel.outer(),
                    }));
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: LABEL,
                        layout: &wide.layout,
                        entries: &[
                            src,
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(output),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: buffer.as_entire_binding(),
                            },
                        ],
                    })
                } else {
                    let buffer = uniform(bytemuck::bytes_of(&SpatialPassUniform {
                        size: [width as f32, height as f32, 0., 0.],
                        params: [
                            0.,
                            f32::from(vertical),
                            kernel.whole_radius() as f32,
                            kernel.fraction(),
                        ],
                        extra: [
                            kernel.normalization(),
                            f32::from(plan.repeat),
                            f32::from(first),
                            f32::from(last),
                        ],
                        aces: [0.; 4],
                        extra1: [kernel.outer(), 0., 0., 0.],
                    }));
                    self.pipelines.bind(
                        Kernel::BoxBlur,
                        &[
                            src,
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: buffer.as_entire_binding(),
                            },
                        ],
                    )
                }
            });
            if let Some(wide) = wide {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: LABEL,
                    timestamp_writes: None,
                });
                pass.set_pipeline(&wide.pipeline);
                pass.set_bind_group(0, &*group, &[]);
                let blocks = if kernel.whole_radius() >= length - 1 {
                    1
                } else {
                    length.div_ceil(GROUP)
                };
                pass.dispatch_workgroups(blocks, lines, 1);
            } else {
                self.pipelines.draw_bound(encoder, Kernel::BoxBlur, output, group);
            }
        }
        Ok(())
    }
}
