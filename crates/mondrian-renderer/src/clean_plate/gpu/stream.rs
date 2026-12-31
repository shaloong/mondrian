use std::num::NonZeroU64;

use mondrian_effects::clean_plate::{CleanPlateAlignedFrame, CleanPlateReprojection};
use mondrian_effects::{EffectFrameExtent, EffectPixelRoi};

use super::{read_band, CleanPlateGpu, POLL_INTERVAL, WORKGROUP_SIZE};
use crate::clean_plate::capture::{blank_pixels, checkpoint, CaptureLayout, PIXEL_BYTES};
use crate::clean_plate::{
    CleanPlateCaptureError, CleanPlateCaptureGrant, CleanPlateGrid, PreparedCleanPlateInputs,
};
use crate::{CpuColorFrame, PreparedClipEffectInputSample};
use mondrian_effects::{clean_plate::CleanPlateSampling, EffectProcessorControl};

pub(super) const LABEL: &str = "mondrian.clean-plate-stream";
const UNIFORM_BYTES: u64 = std::mem::size_of::<StreamUniform>() as u64;

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct StreamUniform {
    destination_roi: [u32; 4],
    source_roi: [u32; 4],
    source_size: [u32; 4],
    transform: [f32; 4],
    edge: [f32; 4],
    step: [u32; 4],
}

impl CleanPlateGpu {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn capture_stream(
        &self,
        inputs: &PreparedCleanPlateInputs,
        grid: CleanPlateGrid,
        sampling: CleanPlateSampling,
        edge_extension: f32,
        mut grant: CleanPlateCaptureGrant,
        gpu_bytes: u64,
        mut resolve: impl FnMut(
            &PreparedClipEffectInputSample,
            &mut EffectProcessorControl<'_>,
        ) -> Result<CpuColorFrame, String>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CpuColorFrame, CleanPlateCaptureError> {
        checkpoint(control)?;
        let mode = match sampling {
            CleanPlateSampling::Average => 1,
            CleanPlateSampling::Maximum => 2,
            CleanPlateSampling::Median => unreachable!("median replays the reference stack"),
        };
        let references = inputs.references().len();
        grant = inputs.reserve_occlusion(grid, grant, false)?;
        let tracked = inputs.fallback.is_some();
        let state_stride = PIXEL_BYTES as u64 + 4 * u64::from(tracked);
        let projections = inputs.projections(grid, edge_extension)?;
        let limits = self.context.device.limits();
        let binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        let dispatch =
            u64::from(limits.max_compute_workgroups_per_dimension) * u64::from(WORKGROUP_SIZE);
        let extent = grid.extent;
        let width = u64::from(extent.width());
        let height = u64::from(extent.height());
        if extent.is_empty() || width > (1 << 24) || height > (1 << 24) {
            return Err(CleanPlateCaptureError::Size);
        }

        let row_bytes = width * PIXEL_BYTES as u64;
        let accumulator_bytes = width
            .checked_mul(height)
            .and_then(|v| v.checked_mul(state_stride))
            .ok_or(CleanPlateCaptureError::Size)?;
        let scratch_rows =
            gpu_bytes.saturating_sub(accumulator_bytes + 2 * UNIFORM_BYTES) / row_bytes;
        let binding_rows = binding / row_bytes;
        // A fractional translation reads a second row at the band boundary.
        // Input and its queue upload occupy two copies of the source band.
        let halo = u64::from(
            projections
                .iter()
                .any(|projection| projection.gpu_controls().0[1].fract() != 0.0),
        );
        let gpu_rows = if scratch_rows >= 3 * height {
            height
        } else {
            scratch_rows.saturating_sub(2 * halo) / 3
        };
        let source_rows = if binding_rows >= height {
            height
        } else {
            binding_rows.saturating_sub(halo)
        };
        let output_rows = binding / (width * state_stride);
        let pixels = width * gpu_rows.min(source_rows).min(height).min(output_rows);
        grant.band_pixels = grant
            .band_pixels
            .min(usize::try_from(pixels.min(dispatch)).unwrap_or(usize::MAX));
        let layout = CaptureLayout::new(extent, references, sampling, grant)?;
        let mut source_pixels = 1;
        for (band, _) in layout.bands() {
            checkpoint(control)?;
            for projection in &projections {
                if let Some(roi) = projection.source_roi(band)? {
                    let pixels = (roi.width() as usize)
                        .checked_mul(roi.height() as usize)
                        .ok_or(CleanPlateCaptureError::Size)?;
                    source_pixels = source_pixels.max(pixels);
                }
            }
        }
        let source_bytes = source_pixels as u64 * PIXEL_BYTES as u64;
        let band_bytes = layout.band_pixels() as u64 * PIXEL_BYTES as u64;
        if source_bytes > binding
            || accumulator_bytes + 2 * source_bytes + band_bytes + 2 * UNIFORM_BYTES > gpu_bytes
        {
            return Err(CleanPlateCaptureError::ActiveBudget);
        }

        let resources = StreamBuffers::new(self, &layout, source_bytes, band_bytes, state_stride);
        let mut pending = None;
        inputs.visit_sources(
            grid,
            projections,
            &mut resolve,
            |reference, projection, source, control| {
                for ((band, _), part) in layout.bands().zip(&resources.parts) {
                    checkpoint(control)?;
                    if let Some(previous) = pending.take() {
                        wait_submission(&self.context.device, previous, control)?;
                    }
                    let roi = match source {
                        Some(source) => projection.source_roi(band)?.map(|roi| (roi, source)),
                        None => None,
                    };
                    let settings = stream_uniform(
                        extent,
                        band,
                        roi.map(|(roi, _)| roi),
                        projection,
                        [
                            references as u32,
                            reference as u32,
                            mode,
                            u32::from(tracked),
                        ],
                    );
                    pending = Some(resources.record(self, part, settings, roi, control)?);
                }
                Ok(())
            },
            control,
        )?;

        // Readback begins after all references have been submitted, including
        // the final conversion from the accumulator to straight RGBA.
        let mut output = blank_pixels(layout.frame_pixels)?;
        for ((_, indices), part) in layout.bands().zip(&resources.parts) {
            checkpoint(control)?;
            let bytes = indices.len() as u64 * PIXEL_BYTES as u64;
            let mut encoder = self
                .context
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
            encoder.copy_buffer_to_buffer(&part.output, 0, &resources.readback, 0, bytes);
            let submission = self.context.queue.submit(std::iter::once(encoder.finish()));
            read_band(
                &self.context.device,
                &resources.readback,
                submission,
                &mut output[indices],
                tracked,
                control,
            )?;
        }
        inputs.finish_capture(grid, output, resolve, control)
    }
}

fn stream_uniform(
    extent: EffectFrameExtent,
    band: EffectPixelRoi,
    roi: Option<EffectPixelRoi>,
    projection: CleanPlateReprojection,
    reference: [u32; 4],
) -> StreamUniform {
    let roi_values = |roi: EffectPixelRoi| [roi.x(), roi.y(), roi.width(), roi.height()];
    let ([dx, dy], [step_x, step_y], expansion) = projection.gpu_controls();
    StreamUniform {
        destination_roi: roi_values(band),
        source_roi: roi.map_or([0; 4], roi_values),
        source_size: [extent.width(), extent.height(), 0, 0],
        transform: [dx, dy, step_x, step_y],
        edge: [expansion, 0.0, 0.0, 0.0],
        step: reference,
    }
}

struct StreamBuffers {
    input: wgpu::Buffer,
    uniform: wgpu::Buffer,
    readback: wgpu::Buffer,
    parts: Vec<StreamPart>,
}

struct StreamPart {
    output: wgpu::Buffer,
    bind: wgpu::BindGroup,
}

impl StreamBuffers {
    fn new(
        gpu: &CleanPlateGpu,
        layout: &CaptureLayout,
        source_bytes: u64,
        band_bytes: u64,
        state_stride: u64,
    ) -> Self {
        use wgpu::BufferUsages as Use;
        let device = &gpu.context.device;
        let buffer = |size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(LABEL),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let input = buffer(source_bytes, Use::STORAGE | Use::COPY_DST);
        let uniform = buffer(UNIFORM_BYTES, Use::UNIFORM | Use::COPY_DST);
        let readback = buffer(band_bytes, Use::MAP_READ | Use::COPY_DST);
        let parts = layout
            .bands()
            .map(|(_, indices)| {
                let output = buffer(
                    indices.len() as u64 * state_stride,
                    Use::STORAGE | Use::COPY_SRC,
                );
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(LABEL),
                    layout: &gpu.streaming.bindings,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: input.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: output.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
                    ],
                });
                StreamPart { output, bind }
            })
            .collect();
        Self { input, uniform, readback, parts }
    }

    fn record(
        &self,
        gpu: &CleanPlateGpu,
        part: &StreamPart,
        settings: StreamUniform,
        source: Option<(EffectPixelRoi, &CleanPlateAlignedFrame<'_>)>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<wgpu::SubmissionIndex, CleanPlateCaptureError> {
        let queue = &gpu.context.queue;
        if let Some((roi, source)) = source {
            let stride = settings.source_size[0] as usize;
            let row_bytes = roi.width() as usize * PIXEL_BYTES;
            let upload_bytes = (row_bytes * roi.height() as usize) as u64;
            let size = NonZeroU64::new(upload_bytes).ok_or(CleanPlateCaptureError::Size)?;
            let mut upload = queue.write_buffer_with(&self.input, 0, size).ok_or_else(|| {
                CleanPlateCaptureError::GpuExecution("could not allocate reference staging".into())
            })?;
            // The active grant always reserves at least one host pixel row.
            // Patch the upload only, never the source's shared storage.
            let mut staging = if source.occlusion().is_some() {
                blank_pixels(roi.width() as usize)?
            } else {
                Vec::new()
            };
            for row in 0..roi.height() as usize {
                if row.is_multiple_of(16) {
                    checkpoint(control)?;
                }
                let start = (roi.y() as usize + row) * stride + roi.x() as usize;
                let offset = row * row_bytes;
                let range = start..start + roi.width() as usize;
                let samples = &source.source_pixels()[range.clone()];
                let values = if let Some(mask) = source.occlusion() {
                    for ((dst, src), alpha) in staging.iter_mut().zip(samples).zip(&mask[range]) {
                        *dst = if *alpha > 0. {
                            mondrian_effects::clean_plate::CLEAN_PLATE_MISSING
                        } else {
                            *src
                        };
                    }
                    staging.as_slice()
                } else {
                    samples
                };
                upload
                    .slice(offset..offset + row_bytes)
                    .copy_from_slice(bytemuck::cast_slice(values));
            }
        }
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&settings));
        let mut encoder = gpu
            .context
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(LABEL),
                timestamp_writes: None,
            });
            pass.set_pipeline(&gpu.streaming.pipeline);
            pass.set_bind_group(0, &part.bind, &[]);
            let pixels = settings.destination_roi[2] * settings.destination_roi[3];
            pass.dispatch_workgroups(pixels.div_ceil(WORKGROUP_SIZE), 1, 1);
        }
        Ok(queue.submit(std::iter::once(encoder.finish())))
    }
}

fn wait_submission(
    device: &wgpu::Device,
    submission: wgpu::SubmissionIndex,
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateCaptureError> {
    loop {
        checkpoint(control)?;
        match device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission.clone()),
            timeout: Some(POLL_INTERVAL),
        }) {
            Ok(_) => return Ok(()),
            Err(wgpu::PollError::Timeout) => {}
            Err(error) => return Err(CleanPlateCaptureError::GpuExecution(error.to_string())),
        }
    }
}
