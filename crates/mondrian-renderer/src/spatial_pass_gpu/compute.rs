//! Typed Float32 compute pipelines. A multi-dispatch job builds one shader
//! module and binding layout, and reuses its input, output and workspace.
use crate::gpu_command::GpuCommandEncoder;
use wgpu::util::DeviceExt as _;

pub(crate) struct ImageStages<T, const N: usize, const STORAGE: usize = 0> {
    label: &'static str,
    controls: std::marker::PhantomData<T>,
    layout: wgpu::BindGroupLayout,
    stages: [wgpu::ComputePipeline; N],
}

impl<T: bytemuck::Pod, const N: usize, const STORAGE: usize> ImageStages<T, N, STORAGE> {
    pub(crate) fn new(
        device: &wgpu::Device,
        label: &'static str,
        shader: &'static str,
        names: [&'static str; N],
        extra_inputs: usize,
    ) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::COMPUTE,
            count: None,
        };
        let texture = |binding| {
            entry(
                binding,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            )
        };
        let mut entries = vec![
            texture(0),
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
                    min_binding_size: wgpu::BufferSize::new(size_of::<T>() as u64),
                },
            ),
        ];
        for i in 0..STORAGE {
            entries.push(entry(
                3 + i as u32,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            ));
        }
        entries.extend((0..extra_inputs).map(|i| texture(3 + (STORAGE + i) as u32)));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(shader.into()),
        });
        let stages = names.map(|entry_point| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        Self {
            label,
            layout,
            stages,
            controls: std::marker::PhantomData,
        }
    }

    pub(crate) fn bind(
        &self,
        device: &wgpu::Device,
        input: &wgpu::TextureView,
        output: &wgpu::TextureView,
        controls: &T,
        extra: &[wgpu::BindGroupEntry<'_>],
    ) -> wgpu::BindGroup {
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(self.label),
            contents: bytemuck::bytes_of(controls),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let entries = [
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(input),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(output),
            },
            wgpu::BindGroupEntry { binding: 2, resource: buffer.as_entire_binding() },
        ];
        let extended;
        let bindings = if extra.is_empty() {
            entries.as_slice()
        } else {
            extended = [entries.as_slice(), extra].concat();
            extended.as_slice()
        };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(self.label),
            layout: &self.layout,
            entries: bindings,
        })
    }

    pub(crate) fn dispatch(
        &self,
        encoder: &mut dyn GpuCommandEncoder,
        group: &wgpu::BindGroup,
        stage: usize,
        x: u32,
        y: u32,
    ) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some(self.label),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.stages[stage]);
        pass.set_bind_group(0, group, &[]);
        pass.dispatch_workgroups(x, y, 1);
    }
}

pub(super) struct ImageCompute<T>(ImageStages<T, 1>);
impl<T: bytemuck::Pod> ImageCompute<T> {
    pub(super) fn new(
        device: &wgpu::Device,
        label: &'static str,
        shader: &'static str,
        entry_point: &'static str,
    ) -> Self {
        Self(ImageStages::new(device, label, shader, [entry_point], 0))
    }
    pub(super) fn bind(
        &self,
        device: &wgpu::Device,
        input: &wgpu::TextureView,
        output: &wgpu::TextureView,
        controls: &T,
    ) -> wgpu::BindGroup {
        self.0.bind(device, input, output, controls, &[])
    }
    pub(super) fn dispatch(
        &self,
        encoder: &mut dyn GpuCommandEncoder,
        group: &wgpu::BindGroup,
        x: u32,
        y: u32,
    ) {
        self.0.dispatch(encoder, group, 0, x, y)
    }
}

/// Bindings 0..=2 match ImageCompute. The writable storage buffer occupies
/// slot 3 and any further input images follow it starting at slot 4.
pub(crate) struct ScratchImageCompute<T, const N: usize, const INPUTS: usize = 1>(
    ImageStages<T, N, 1>,
);
impl<T: bytemuck::Pod, const N: usize, const INPUTS: usize> ScratchImageCompute<T, N, INPUTS> {
    pub(crate) fn new(
        device: &wgpu::Device,
        label: &'static str,
        shader: &'static str,
        entries: [&'static str; N],
    ) -> Self {
        const {
            assert!(INPUTS > 0 && N > 0);
        }
        Self(ImageStages::new(device, label, shader, entries, INPUTS - 1))
    }
    pub(crate) fn bind(
        &self,
        device: &wgpu::Device,
        inputs: [&wgpu::TextureView; INPUTS],
        output: &wgpu::TextureView,
        controls: &T,
        scratch: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let extra: [_; INPUTS] = std::array::from_fn(|i| wgpu::BindGroupEntry {
            binding: 3 + i as u32,
            resource: if i == 0 {
                scratch.as_entire_binding()
            } else {
                wgpu::BindingResource::TextureView(inputs[i])
            },
        });
        self.0.bind(device, inputs[0], output, controls, &extra)
    }
    pub(crate) fn dispatch(
        &self,
        encoder: &mut dyn GpuCommandEncoder,
        group: &wgpu::BindGroup,
        stage: usize,
        x: u32,
        y: u32,
    ) {
        self.0.dispatch(encoder, group, stage, x, y)
    }
}

pub(super) type Sharpen = ImageCompute<[[f32; 4]; 2]>;

impl Sharpen {
    pub(super) fn sharpen(device: &wgpu::Device) -> Self {
        Self::new(
            device,
            "mondrian.effect-spatial.sharpen",
            include_str!("sharpen.wgsl"),
            "sharpen",
        )
    }
}
