use std::io::{self, Read, Seek, Write};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use mondrian_effects::clean_plate::CleanPlateSampling;
use mondrian_effects::EffectProcessorControl;

use super::capture::{checkpoint, PIXEL_BYTES};
use super::{
    CleanPlateCaptureError, CleanPlateCaptureGrant, CleanPlateGrid, PreparedCleanPlateInputs,
};
use crate::temporal_gpu::ReadbackMapLease;
use crate::{CpuColorFrame, GpuContext, PreparedClipEffectInputSample};

const LABEL: &str = "mondrian.clean-plate-median";
const WORKGROUP_SIZE: u32 = 32;
const SETTINGS_BYTES: u64 = 16;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

mod stream;

/// Dedicated Float32 Clean Plate reduction on a shared Renderer device.
pub struct CleanPlateGpu {
    context: Arc<GpuContext>,
    median: GpuKernel,
    streaming: GpuKernel,
}

struct GpuKernel {
    pipeline: wgpu::ComputePipeline,
    bindings: wgpu::BindGroupLayout,
}

impl GpuKernel {
    fn new(device: &wgpu::Device, label: &str, wgsl: &'static str, entry: &str) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(label),
            layout: None,
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        });
        let bindings = pipeline.get_bind_group_layout(0);
        Self { pipeline, bindings }
    }
}

impl CleanPlateGpu {
    /// Create a plate processor scoped to the supplied GPU context.
    pub fn new(context: Arc<GpuContext>) -> Self {
        let median = GpuKernel::new(
            &context.device,
            LABEL,
            include_str!("median.wgsl"),
            "reduce_band",
        );
        let streaming = GpuKernel::new(
            &context.device,
            stream::LABEL,
            include_str!("gpu/stream.wgsl"),
            "stream_band",
        );
        Self { context, median, streaming }
    }

    /// Capture historical references once. Median replays bands from backing.
    /// Pixels lacking evidence may require one additional current input.
    /// Average and Maximum reproject and accumulate on the device without
    /// backing, and read each output band after the entire window is complete.
    /// CPU active/spill and GPU buffers use separate grants.
    #[allow(clippy::too_many_arguments)]
    pub fn capture<B: Read + Write + Seek>(
        &self,
        inputs: &PreparedCleanPlateInputs,
        grid: CleanPlateGrid,
        sampling: CleanPlateSampling,
        edge_extension: f32,
        mut grant: CleanPlateCaptureGrant,
        gpu_band_bytes: u64,
        open_backing: impl FnOnce(u64) -> io::Result<B>,
        resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, CleanPlateCaptureError> {
        if sampling != CleanPlateSampling::Median {
            return self.capture_stream(
                inputs,
                grid,
                sampling,
                edge_extension,
                grant,
                gpu_band_bytes,
                resolve,
                control,
            );
        }
        let references = inputs.references().len();
        if references > 1 {
            let limits = self.context.device.limits();
            let max_binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
            let max_dispatch =
                u64::from(limits.max_compute_workgroups_per_dimension) * u64::from(WORKGROUP_SIZE);
            // GPU input and queue upload, plus output and readback. Uniform
            // upload is accounted separately from the per-pixel planes.
            let bytes_per_pixel = (2 * references as u64 + 2) * PIXEL_BYTES as u64;
            let max_band_pixels = (gpu_band_bytes.saturating_sub(2 * SETTINGS_BYTES)
                / bytes_per_pixel)
                .min(max_dispatch);
            grant.band_pixels =
                grant.band_pixels.min(usize::try_from(max_band_pixels).unwrap_or(usize::MAX));
            grant.band_input_bytes =
                grant.band_input_bytes.min(usize::try_from(max_binding).unwrap_or(usize::MAX));
        }
        let mut buffers = None;
        inputs.capture_with_median(
            grid,
            CleanPlateSampling::Median,
            edge_extension,
            grant,
            open_backing,
            resolve,
            |samples, output, control| {
                let resources =
                    buffers.get_or_insert_with(|| self.buffers(samples.len(), output.len()));
                self.reduce(
                    resources,
                    samples,
                    references,
                    output,
                    inputs.fallback.is_some(),
                    control,
                )
            },
            control,
        )
    }

    fn buffers(&self, input_pixels: usize, output_pixels: usize) -> MedianBuffers {
        use wgpu::BufferUsages as Use;
        let device = &self.context.device;
        let buffer = |size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(LABEL),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let input = buffer(
            (input_pixels * PIXEL_BYTES) as u64,
            Use::STORAGE | Use::COPY_DST,
        );
        let bytes = (output_pixels * PIXEL_BYTES) as u64;
        let output = buffer(bytes, Use::STORAGE | Use::COPY_SRC);
        let readback = buffer(bytes, Use::MAP_READ | Use::COPY_DST);
        let settings = buffer(SETTINGS_BYTES, Use::UNIFORM | Use::COPY_DST);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &self.median.bindings,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: input.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: output.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: settings.as_entire_binding() },
            ],
        });
        MedianBuffers { input, output, readback, settings, bind }
    }

    fn reduce(
        &self,
        buffers: &MedianBuffers,
        samples: &[[f32; 4]],
        references: usize,
        output: &mut [[f32; 4]],
        allow_missing: bool,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<(), CleanPlateCaptureError> {
        checkpoint(control)?;
        let device = &self.context.device;
        let queue = &self.context.queue;
        let pixels = output.len() as u32;
        let result_bytes = u64::from(pixels) * PIXEL_BYTES as u64;
        let settings = [pixels, references as u32, 0, 0];
        queue.write_buffer(&buffers.input, 0, bytemuck::cast_slice(samples));
        queue.write_buffer(&buffers.settings, 0, bytemuck::bytes_of(&settings));
        let mut encoder =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
        {
            let mut compute = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            compute.set_pipeline(&self.median.pipeline);
            compute.set_bind_group(0, &buffers.bind, &[]);
            compute.dispatch_workgroups(pixels.div_ceil(WORKGROUP_SIZE), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&buffers.output, 0, &buffers.readback, 0, result_bytes);
        let submission = queue.submit(std::iter::once(encoder.finish()));
        read_band(
            device,
            &buffers.readback,
            submission,
            output,
            allow_missing,
            control,
        )
    }
}

fn read_band(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    submission: wgpu::SubmissionIndex,
    output: &mut [[f32; 4]],
    allow_missing: bool,
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateCaptureError> {
    let slice = buffer.slice(..(output.len() * PIXEL_BYTES) as u64);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    let _lease = ReadbackMapLease::new(buffer);
    let failed = CleanPlateCaptureError::GpuReadback;
    loop {
        match rx.try_recv() {
            Ok(result) => {
                result.map_err(|error| failed(error.to_string()))?;
                break;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(failed("map callback was dropped".into()))
            }
        }
        checkpoint(control)?;
        match device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission.clone()),
            timeout: Some(POLL_INTERVAL),
        }) {
            Ok(_) | Err(wgpu::PollError::Timeout) => {}
            Err(error) => return Err(failed(error.to_string())),
        }
    }
    checkpoint(control)?;
    let mapped = slice.get_mapped_range().map_err(|error| failed(error.to_string()))?;
    let pixels: &[[f32; 4]] =
        bytemuck::try_cast_slice(&mapped).map_err(|error| failed(error.to_string()))?;
    if pixels.len() != output.len()
        || pixels.iter().any(|pixel| {
            if allow_missing && *pixel == mondrian_effects::clean_plate::CLEAN_PLATE_MISSING {
                return false;
            }
            !pixel.iter().all(|value| value.is_finite()) || !(0.0..=1.0).contains(&pixel[3])
        })
    {
        return Err(failed(
            "mapped band violates the Float32 output contract".into(),
        ));
    }
    output.copy_from_slice(pixels);
    Ok(())
}

struct MedianBuffers {
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    readback: wgpu::Buffer,
    settings: wgpu::Buffer,
    bind: wgpu::BindGroup,
}
