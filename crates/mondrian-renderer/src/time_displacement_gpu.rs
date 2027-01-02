//! Streaming, private device target for a frozen displacement partition.
//! Only indices travel to the device. Prefix pictures never leave it.
mod prefix;
pub(crate) mod result;

use crate::spatial_pass_gpu::ImageStages;
use mondrian_core::{ExecutionCancellationToken, ImageSampling, TimelineTime};
use mondrian_effects::time_displacement::{DisplacementError, DisplacementPlan};
use std::time::{Duration, Instant};

const LABEL: &str = "mondrian.time_displacement";
const CHUNK: usize = 1 << 20;
const UNIFORM_BYTES: u64 = 16;

#[derive(Debug, thiserror::Error)]
pub enum DisplacementGpuError {
    #[error(transparent)]
    Plan(#[from] DisplacementError),
    #[error("device limits cannot represent this displacement grid")]
    Limits,
    #[error("time displacement needs {required} device bytes, only {available} available")]
    Budget { required: u64, available: u64 },
    #[error("time displacement exceeded the device execution deadline")]
    Deadline,
    #[error("device wait failed: {0}")]
    Wait(#[from] wgpu::PollError),
}

type Result<T> = std::result::Result<T, DisplacementGpuError>;
pub struct TimeDisplacementGpu(ImageStages<[u32; 4], 1, 1>);

/// A failed operation, including a timeout, invalidates the entire target.
/// No partially accumulated texture is exposed, even during cancellation.
pub struct DeviceDisplacement<'a> {
    kernel: &'a TimeDisplacementGpu,
    device: &'a wgpu::Device,
    plan: &'a DisplacementPlan,
    next: usize,
    target: wgpu::Texture,
    indices: wgpu::Buffer,
    failed: bool,
}

fn index_bytes(plan: &DisplacementPlan) -> u64 {
    let n = plan.samples().iter().map(|s| s.pixel_count()).max().unwrap_or(0);
    u64::from(n.min(CHUNK as u32)) * 4
}

impl TimeDisplacementGpu {
    pub fn new(device: &wgpu::Device) -> Self {
        Self(ImageStages::new(
            device,
            LABEL,
            include_str!("time_displacement_gpu/scatter.wgsl"),
            ["scatter"],
            0,
        ))
    }

    /// Private result plus the device index buffer, one in-flight staging
    /// upload and its uniform. Caller charges retained plan and source leases.
    pub fn working_set_bytes(plan: &DisplacementPlan) -> u64 {
        plan.indices().len() as u64 * 16 + 2 * (index_bytes(plan) + UNIFORM_BYTES)
    }

    pub fn accumulator<'a>(
        &'a self,
        device: &'a wgpu::Device,
        plan: &'a DisplacementPlan,
        budget: u64,
    ) -> Result<DeviceDisplacement<'a>> {
        let required = Self::working_set_bytes(plan);
        if required > budget {
            return Err(DisplacementGpuError::Budget { required, available: budget });
        }
        let (width, height) = (plan.extent().width(), plan.extent().height());
        let size = index_bytes(plan);
        let limits = device.limits();
        if size == 0
            || size > limits.max_buffer_size
            || size > limits.max_storage_buffer_binding_size
            || width.max(height) > limits.max_texture_dimension_2d
            || size.div_ceil(4 * 256) > u64::from(limits.max_compute_workgroups_per_dimension)
        {
            return Err(DisplacementGpuError::Limits);
        }
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(LABEL),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let indices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(DeviceDisplacement {
            kernel: self,
            device,
            plan,
            next: 0,
            target,
            indices,
            failed: false,
        })
    }
}

impl DeviceDisplacement<'_> {
    /// A return from this call releases the prefix for recycling. Limit the
    /// upload and submission backlog to one bounded chunk, including on 8K.
    pub fn push(
        &mut self,
        queue: &wgpu::Queue,
        time: TimelineTime,
        source: &wgpu::Texture,
        sampling: ImageSampling,
        deadline: Instant,
        cancel: &ExecutionCancellationToken,
    ) -> Result<()> {
        if std::mem::replace(&mut self.failed, true) {
            return Err(DisplacementError::Incomplete.into());
        }
        let sample = self
            .plan
            .samples()
            .get(self.next)
            .filter(|s| s.time() == time)
            .ok_or(DisplacementError::Sequence)?;
        if sampling != self.plan.sampling()
            || source.size() != self.target.size()
            || source.format() != self.target.format()
            || source.dimension() != wgpu::TextureDimension::D2
            || source.mip_level_count() != 1
            || source.sample_count() != 1
            || !source.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        {
            return Err(DisplacementError::InvalidImage.into());
        }
        let check = || -> Result<Duration> {
            if cancel.is_canceled() {
                return Err(DisplacementError::Cancelled.into());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(DisplacementGpuError::Deadline);
            }
            Ok(remaining.min(Duration::from_millis(20)))
        };
        let input = source.create_view(&Default::default());
        let output = self.target.create_view(&Default::default());
        let first = sample.first_index() as usize;
        let end = first + sample.pixel_count() as usize;
        for indices in self.plan.indices()[first..end].chunks(CHUNK) {
            check()?;
            let n = indices.len() as u32;
            let group = self.kernel.0.bind(
                self.device,
                &input,
                &output,
                &[n, source.width(), 0, 0],
                &[wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.indices.as_entire_binding(),
                }],
            );
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
            self.kernel.0.dispatch(&mut encoder, &group, 0, n.div_ceil(256), 1);
            queue.write_buffer(&self.indices, 0, bytemuck::cast_slice(indices));
            let submission = queue.submit([encoder.finish()]);
            loop {
                match self.device.poll(wgpu::PollType::Wait {
                    submission_index: Some(submission.clone()),
                    timeout: Some(check()?),
                }) {
                    Ok(_) => break,
                    Err(wgpu::PollError::Timeout) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        check()?;
        self.next += 1;
        self.failed = false;
        Ok(())
    }

    pub fn finish(self, cancel: &ExecutionCancellationToken) -> Result<wgpu::Texture> {
        if cancel.is_canceled() {
            return Err(DisplacementError::Cancelled.into());
        }
        if self.failed || self.next != self.plan.samples().len() {
            return Err(DisplacementError::Incomplete.into());
        }
        Ok(self.target)
    }
}
