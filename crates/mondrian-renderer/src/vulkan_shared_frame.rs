//! Admit a settled packed Vulkan buffer into a renderer-owned graph texture.

use std::time::Instant;

use mondrian_effects::EffectAlphaMaterializationAdmission;

use crate::color_frame::{
    ColorFrameAlpha, GpuColorFrameHandle, GpuColorFrameResource, GpuColorFrameWgpuResource,
};
use crate::context::{VulkanReleasedStorage, VulkanShaderAcquire};
pub use crate::shared_frame_validation::SharedFrameError as VulkanSharedFrameError;
use crate::shared_frame_validation::{
    remaining, SharedFrameValidationStatus, SharedFrameValidator, SubmittedValidation,
};

/// An external producer has initialized the entire allocation, ended every
/// access and signaled the original Vulkan semaphore.
pub struct VulkanSharedFrameSource(VulkanReleasedStorage);

impl VulkanSharedFrameSource {
    /// # Safety
    /// The producer must have proved settlement of this exact buffer and
    /// signaled its original semaphore for one renderer acquire.
    pub unsafe fn from_returned(storage: VulkanReleasedStorage) -> Self {
        Self(storage)
    }

    pub fn allocation_bytes(&self) -> u64 {
        self.0.allocation_bytes()
    }
}

/// Device-bound validation of packed, bottom-up RGBA32Float Vulkan outputs.
pub struct VulkanSharedFrameAdmission {
    validator: SharedFrameValidator,
}

impl VulkanSharedFrameAdmission {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, VulkanSharedFrameError> {
        // SAFETY: the guards only inspect the live device and queue identities.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }
            .ok_or(VulkanSharedFrameError::DeviceMismatch)?;
        let queue_hal = unsafe { queue.as_hal::<wgpu::hal::api::Vulkan>() }
            .filter(|queue| queue.raw_device().handle() == hal.raw_device().handle())
            .ok_or(VulkanSharedFrameError::DeviceMismatch)?;
        drop(queue_hal);
        drop(hal);
        Ok(Self {
            validator: SharedFrameValidator::new(
                device,
                queue,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
                concat!(
                    include_str!("vulkan_shared_frame.wgsl"),
                    include_str!("shared_frame_validation.wgsl"),
                ),
            ),
        })
    }

    pub(crate) fn poll_retirement(&self) -> Result<(), VulkanSharedFrameError> {
        self.validator.poll_retirement()
    }

    pub(crate) fn admit_frontier(
        &mut self,
        frame: mondrian_effects::EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        granted_bytes: u64,
        deadline: Instant,
        canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, VulkanSharedFrameError> {
        let (source, alpha) = Self::frontier_source(frame, &handle)?;
        self.admit(source, handle, alpha, granted_bytes, deadline, canceled)
    }

    pub(crate) fn record_frontier(
        &self,
        frame: mondrian_effects::EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
    ) -> Result<
        (
            GpuColorFrameResource<GpuColorFrameWgpuResource>,
            SharedFrameValidationStatus,
            VulkanShaderAcquire,
        ),
        VulkanSharedFrameError,
    > {
        let (source, alpha) = Self::frontier_source(frame, &handle)?;
        let (mode, _) = self.prepare(&source, &handle, alpha, u64::MAX)?;
        // SAFETY: the typed return source proves settlement. The Viewer holds
        // the acquire receipt for the same submission as these shader reads.
        let (acquire, (frame, status)) = unsafe {
            source.0.record_returned(&self.validator.queue, |buffer| {
                self.validator.record(buffer.as_entire_binding(), handle, mode, encoder)
            })
        }?;
        Ok((frame, status, acquire))
    }

    fn frontier_source(
        frame: mondrian_effects::EffectGpuFrontierFrame,
        handle: &GpuColorFrameHandle,
    ) -> Result<
        (
            VulkanSharedFrameSource,
            (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        ),
        VulkanSharedFrameError,
    > {
        if !matches!(
            frame.request().device(),
            mondrian_effects::EffectGpuFrameDevice::Vulkan { .. }
        ) {
            return Err(VulkanSharedFrameError::DeviceMismatch);
        }
        let alpha = crate::shared_frame_validation::frontier_alpha(&frame, handle)?;
        let bytes = frame.retained_bytes();
        let source: VulkanSharedFrameSource =
            frame.into_payload().ok_or(VulkanSharedFrameError::ImportFailed)?;
        if source.allocation_bytes() != bytes as u64 {
            return Err(VulkanSharedFrameError::LayoutMismatch);
        }
        Ok((source, alpha))
    }

    /// Renderer grant covers the normalized texture and both status buffers.
    /// The producer holds the physical external allocation separately.
    pub fn required_bytes(handle: &GpuColorFrameHandle) -> Option<u64> {
        SharedFrameValidator::required_bytes(handle)
    }

    fn prepare(
        &self,
        source: &VulkanSharedFrameSource,
        handle: &GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        granted_bytes: u64,
    ) -> Result<(usize, u64), VulkanSharedFrameError> {
        let storage = &source.0;
        if storage.device() != &self.validator.device {
            return Err(VulkanSharedFrameError::DeviceMismatch);
        }
        let (mode, retained_bytes) =
            self.validator
                .prepare(handle, alpha, granted_bytes, storage.allocation_bytes())?;
        let descriptor = handle.descriptor();
        let logical_bytes = u64::from(descriptor.width) * u64::from(descriptor.height) * 16;
        if storage.logical_bytes() != logical_bytes {
            return Err(VulkanSharedFrameError::LayoutMismatch);
        }
        Ok((mode, retained_bytes))
    }

    /// Acquire and normalize one returned buffer on the renderer queue. Only
    /// a successful GPU status word authorizes publication to the graph.
    pub fn admit(
        &mut self,
        source: VulkanSharedFrameSource,
        handle: GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        granted_bytes: u64,
        deadline: Instant,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, VulkanSharedFrameError> {
        remaining(deadline, &mut canceled)?;
        self.validator.poll_retirement()?;
        let (mode, retained_bytes) = self.prepare(&source, &handle, alpha, granted_bytes)?;
        let VulkanSharedFrameSource(storage) = source;
        remaining(deadline, &mut canceled)?;
        let mut recorded = None;
        // SAFETY: the return source proves initialization and semaphore
        // settlement. Only this validation command reads the imported buffer.
        let submission = unsafe {
            storage.submit_returned(&self.validator.queue, |buffer| {
                let mut encoder = self.validator.device.create_command_encoder(&Default::default());
                recorded = Some(self.validator.record(
                    buffer.as_entire_binding(),
                    handle,
                    mode,
                    &mut encoder,
                ));
                encoder.finish()
            })
        }?;
        let (output, status) = recorded.expect("successful Vulkan acquire recorded its consumer");
        self.validator.finish(
            SubmittedValidation { submission, output, status, retained_bytes },
            deadline,
            &mut canceled,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ColorFrameDescriptor, ColorFrameDomain, ColorFrameEncoding, ColorFrameResidency,
        ColorFrameSpace, GpuColorFrameIdAllocator, GpuColorFrameReadback,
        GpuColorFrameReadbackPlan, GpuColorFrameTextureFormat, GpuContext,
    };
    use mondrian_core::WorkingColorSpace;
    use std::{sync::mpsc, time::Duration};
    use wgpu::util::DeviceExt;

    #[tokio::test]
    #[ignore = "requires a physical Vulkan wgpu device"]
    async fn packed_source_admits_only_finite_normalized_graph_pixels() {
        use ColorFrameAlpha::*;
        use EffectAlphaMaterializationAdmission::{FiniteStraightCoverage, Preserve};

        let context = GpuContext::new().await.unwrap();
        let validator = VulkanSharedFrameAdmission::new(&context.device, &context.queue)
            .unwrap()
            .validator;
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        let timeout = Duration::from_secs(6);
        let exceptional = [f32::from_bits(1), -0.0, -2.0, 1.5];
        let cases = [
            (
                StraightFloat,
                Preserve,
                StraightFloat,
                exceptional,
                Some(exceptional),
            ),
            (
                Opaque,
                Preserve,
                Opaque,
                [0.25, 0.5, 2.0, f32::NAN],
                Some([0.25, 0.5, 2.0, 1.0]),
            ),
            (
                PremultipliedFloat,
                FiniteStraightCoverage,
                StraightCoverage,
                [0.125, 0.25, -0.5, 0.25],
                Some([0.5, 1.0, -2.0, 0.25]),
            ),
            (
                StraightCoverage,
                Preserve,
                StraightCoverage,
                exceptional,
                None,
            ),
            (
                StraightFloat,
                Preserve,
                StraightFloat,
                [f32::INFINITY, 0.0, 0.0, 1.0],
                None,
            ),
            (
                PremultipliedFloat,
                FiniteStraightCoverage,
                StraightCoverage,
                [1.0, 0.0, 0.0, 0.0],
                None,
            ),
        ];
        for (source_alpha, policy, destination_alpha, sample, expected) in cases {
            let handle = GpuColorFrameHandle::new(
                ids.allocate().unwrap(),
                ColorFrameDescriptor {
                    width: 1,
                    height: 2,
                    color_space: ColorFrameSpace::Working(WorkingColorSpace::LinearRec709),
                    domain: ColorFrameDomain::Effect,
                    encoding: ColorFrameEncoding::LinearFloat,
                    residency: ColorFrameResidency::Gpu,
                    alpha: destination_alpha,
                },
                GpuColorFrameTextureFormat::Rgba32Float,
                "packed validation graph frame",
            )
            .unwrap();
            let other = [0.25, 0.5, 0.75, 1.0];
            let packed = [sample, other]; // OpenFX stores the bottom row first.
            let physical = std::mem::size_of_val(&packed) as u64;
            let required = SharedFrameValidator::required_bytes(&handle).unwrap();
            let (mode, retained_bytes) =
                validator.prepare(&handle, (source_alpha, policy), required, physical).unwrap();
            assert_eq!(retained_bytes, required + physical);
            let source = context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("packed validation source"),
                contents: bytemuck::cast_slice(&packed),
                usage: wgpu::BufferUsages::STORAGE,
            });
            let mut encoder = context.device.create_command_encoder(&Default::default());
            let (output, status) = validator.record(
                source.as_entire_binding(),
                handle.clone(),
                mode,
                &mut encoder,
            );
            let plan = GpuColorFrameReadbackPlan::encoded_rgba32float(handle).unwrap();
            let readback =
                GpuColorFrameReadback::record_copy(&context.device, &mut encoder, &plan, &output)
                    .unwrap();
            let submission = context.queue.submit([encoder.finish()]);
            let result = validator.finish(
                SubmittedValidation {
                    submission: submission.clone(),
                    output,
                    status,
                    retained_bytes,
                },
                Instant::now() + timeout,
                &mut || false,
            );
            if let Some(expected) = expected {
                assert!(result.is_ok());
                let slice = readback.slice(..);
                let (send, receive) = mpsc::channel();
                slice.map_async(wgpu::MapMode::Read, move |result| {
                    send.send(result).unwrap()
                });
                context
                    .device
                    .poll(wgpu::PollType::Wait {
                        submission_index: Some(submission),
                        timeout: Some(timeout),
                    })
                    .unwrap();
                receive.recv_timeout(timeout).unwrap().unwrap();
                let pixels =
                    plan.unpack_mapped_rgba32float(&slice.get_mapped_range().unwrap()).unwrap();
                let bits: Vec<_> = pixels.into_iter().map(f32::to_bits).collect();
                assert_eq!(
                    bits,
                    [other, expected].into_iter().flatten().map(f32::to_bits).collect::<Vec<_>>()
                );
                readback.unmap();
            } else {
                assert!(matches!(
                    result,
                    Err(VulkanSharedFrameError::InvalidSamples)
                ));
            }
        }
    }
}
