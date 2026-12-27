//! Admit a settled bottom-up RGBA32Float IOSurface into a renderer-owned frame.
use std::ffi::c_void;
use std::num::NonZeroU64;
use std::ptr::NonNull;
use std::time::Instant;

use mondrian_effects::EffectAlphaMaterializationAdmission;
use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage,
};

use crate::color_frame::{
    ColorFrameAlpha, GpuColorFrameHandle, GpuColorFrameResource, GpuColorFrameWgpuResource,
};
pub use crate::shared_frame_validation::SharedFrameError as MetalSharedFrameError;
pub(crate) use crate::shared_frame_validation::SharedFrameValidationStatus as MetalValidationStatus;
use crate::shared_frame_validation::{remaining, SharedFrameValidator, SubmittedValidation};

// Moves only a CF retain into wgpu's deferred texture cleanup. No pixels or
// mutable IOSurface metadata are accessed on this callback thread.
struct SurfaceRetain {
    _surface: CFRetained<IOSurfaceRef>,
}
// SAFETY: CoreFoundation retain/release is thread-safe, and the holder exposes
// no operations on the surface.
unsafe impl Send for SurfaceRetain {}
unsafe impl Sync for SurfaceRetain {}

/// Owns one settled IOSurface retain during the Effects-to-renderer handoff.
pub struct MetalSharedFrameSource(SurfaceRetain);

struct MetalFrontierPayload {
    surface: CFRetained<IOSurfaceRef>,
    registry_id: NonZeroU64,
    alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
}

impl MetalSharedFrameSource {
    /// # Safety
    /// The pointer transfers one owning IOSurface retain. The authenticated
    /// producer has relinquished all mutable access to the surface.
    pub unsafe fn from_retained(surface: NonNull<c_void>) -> Self {
        // SAFETY: the provider transferred a live CoreFoundation retain.
        Self(SurfaceRetain {
            _surface: unsafe { CFRetained::from_raw(surface.cast()) },
        })
    }
}

/// Device-bound admission pass. The source is quarantined until the exact
/// normalization submission has returned a clean validation status.
pub struct MetalSharedFrameAdmission {
    validator: SharedFrameValidator,
}

impl MetalSharedFrameAdmission {
    /// The device and queue must come from the same renderer context.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, MetalSharedFrameError> {
        if crate::context::metal_device_registry_id(device).is_none() {
            return Err(MetalSharedFrameError::DeviceMismatch);
        }
        Ok(Self {
            validator: SharedFrameValidator::new(
                device,
                queue,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                concat!(
                    include_str!("shared_frame_texture.wgsl"),
                    include_str!("shared_frame_validation.wgsl"),
                ),
            ),
        })
    }

    pub(crate) fn poll_retirement(&self) -> Result<(), MetalSharedFrameError> {
        self.validator.poll_retirement()
    }

    pub fn required_bytes(handle: &GpuColorFrameHandle) -> Option<u64> {
        SharedFrameValidator::required_bytes(handle)
    }

    /// Validate and normalize a settled shared frame. The raw texture is only
    /// sampled in this pass. The returned resource can enter the graph table.
    /// After an early stop, queue completion retains the physical charge.
    /// Further admissions on this owner require the retirement receipt.
    ///
    /// # Safety
    /// `surface` must point to a live IOSurface with a retained reference owned
    /// by the caller through this call. The producer must have completed its
    /// writes and relinquished all mutable access before admission begins.
    pub unsafe fn admit(
        &mut self,
        surface: NonNull<c_void>,
        registry_id: NonZeroU64,
        handle: GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        granted_bytes: u64,
        deadline: Instant,
        canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, MetalSharedFrameError> {
        // SAFETY: the caller owns a live, immutable IOSurface for this import.
        let surface = unsafe { CFRetained::retain(surface.cast::<IOSurfaceRef>()) };
        self.admit_owned(
            surface,
            registry_id,
            handle,
            alpha,
            granted_bytes,
            deadline,
            canceled,
        )
    }

    /// Consume a device result from the original Effects bank. The exact
    /// producer association comes from its image layout and compiled transfer.
    pub fn admit_frontier(
        &mut self,
        frame: mondrian_effects::EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        granted_bytes: u64,
        deadline: Instant,
        canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, MetalSharedFrameError> {
        let MetalFrontierPayload { surface, registry_id, alpha } =
            Self::frontier_payload(frame, &handle)?;
        self.admit_owned(
            surface,
            registry_id,
            handle,
            alpha,
            granted_bytes,
            deadline,
            canceled,
        )
    }

    /// Record normalization before the consumer, with the status mapped on
    /// submission. The caller must require the status before publication.
    pub(crate) fn record_frontier(
        &self,
        frame: mondrian_effects::EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
    ) -> Result<
        (
            GpuColorFrameResource<GpuColorFrameWgpuResource>,
            MetalValidationStatus,
        ),
        MetalSharedFrameError,
    > {
        let MetalFrontierPayload { surface, registry_id, alpha } =
            Self::frontier_payload(frame, &handle)?;
        let (source, mode, _) =
            self.prepare_import(surface, registry_id, &handle, alpha, u64::MAX)?;
        Ok(self.record_validation(source, handle, mode, encoder))
    }

    fn frontier_payload(
        frame: mondrian_effects::EffectGpuFrontierFrame,
        handle: &GpuColorFrameHandle,
    ) -> Result<MetalFrontierPayload, MetalSharedFrameError> {
        use mondrian_effects::EffectGpuFrameDevice;
        let request = frame.request();
        let alpha = crate::shared_frame_validation::frontier_alpha(&frame, handle)?;
        let EffectGpuFrameDevice::Metal(registry_id) = request.device();
        let bytes = frame.retained_bytes();
        let MetalSharedFrameSource(surface) =
            frame.into_payload().ok_or(MetalSharedFrameError::ImportFailed)?;
        if surface._surface.alloc_size() != bytes {
            return Err(MetalSharedFrameError::LayoutMismatch);
        }
        Ok(MetalFrontierPayload { surface: surface._surface, registry_id, alpha })
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_owned(
        &mut self,
        surface: CFRetained<IOSurfaceRef>,
        registry_id: NonZeroU64,
        handle: GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        granted_bytes: u64,
        deadline: Instant,
        canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, MetalSharedFrameError> {
        let mut canceled = canceled;
        remaining(deadline, &mut canceled)?;
        self.poll_retirement()?;
        let (source, mode, retained_bytes) =
            self.prepare_import(surface, registry_id, &handle, alpha, granted_bytes)?;
        let submitted = self.submit_validation(
            source,
            handle,
            mode,
            retained_bytes,
            deadline,
            &mut canceled,
        )?;
        self.validator.finish(submitted, deadline, &mut canceled)
    }

    fn prepare_import(
        &self,
        surface: CFRetained<IOSurfaceRef>,
        registry_id: NonZeroU64,
        handle: &GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        granted_bytes: u64,
    ) -> Result<(wgpu::Texture, usize, u64), MetalSharedFrameError> {
        let descriptor = handle.descriptor();
        let (mode, retained_bytes) =
            self.validator
                .prepare(handle, alpha, granted_bytes, surface.alloc_size() as u64)?;
        let source = self.import(surface, registry_id, descriptor.width, descriptor.height)?;
        Ok((source, mode, retained_bytes))
    }

    fn import(
        &self,
        surface: CFRetained<IOSurfaceRef>,
        registry_id: NonZeroU64,
        width: u32,
        height: u32,
    ) -> Result<wgpu::Texture, MetalSharedFrameError> {
        let row = surface.bytes_per_row();
        if surface.width() != width as usize
            || surface.height() != height as usize
            || surface.plane_count() != 0
            || surface.bytes_per_element() != 16
            || surface.pixel_format() != objc2_core_video::kCVPixelFormatType_128RGBAFloat
            || row < width as usize * 16
            || surface.alloc_size() / row < height as usize
        {
            return Err(MetalSharedFrameError::LayoutMismatch);
        }
        // SAFETY: the HAL guard pins the exact device while building its texture.
        let device = unsafe { self.validator.device.as_hal::<wgpu::hal::api::Metal>() }
            .ok_or(MetalSharedFrameError::DeviceMismatch)?;
        if device.raw_device().registryID() != registry_id.get() {
            return Err(MetalSharedFrameError::DeviceMismatch);
        }
        // SAFETY: both dimensions are nonzero and within this Metal device's
        // WebGPU 2D limits. The descriptor matches the verified surface layout.
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::RGBA32Float,
                width as usize,
                height as usize,
                false,
            )
        };
        desc.setStorageMode(MTLStorageMode::Shared);
        desc.setUsage(MTLTextureUsage::ShaderRead);
        let texture = device
            .raw_device()
            .newTextureWithDescriptor_iosurface_plane(&desc, &surface, 0)
            .ok_or(MetalSharedFrameError::ImportFailed)?;
        let retain = SurfaceRetain { _surface: surface };
        // SAFETY: the resource belongs to this device and exactly matches this
        // single-plane, single-mip, single-sample descriptor. wgpu keeps the
        // surface retain alive until the HAL texture is released.
        let raw = unsafe {
            wgpu::hal::metal::Device::texture_from_raw(
                texture,
                wgpu::TextureFormat::Rgba32Float,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width, height, depth: 1 },
                Some(Box::new(move || drop(retain))),
            )
        };
        drop(device);
        // SAFETY: the exact device and shape are verified above. The terminal
        // Render receipt guarantees initialized storage without concurrent writes.
        Ok(unsafe {
            self.validator.device.create_texture_from_hal::<wgpu::hal::api::Metal>(
                raw,
                &wgpu::TextureDescriptor {
                    label: Some("settled shared Float32 surface"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba32Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::wgt::TextureUses::RESOURCE,
            )
        })
    }

    fn submit_validation(
        &self,
        source: wgpu::Texture,
        handle: GpuColorFrameHandle,
        mode: usize,
        retained_bytes: u64,
        deadline: Instant,
        canceled: &mut impl FnMut() -> bool,
    ) -> Result<SubmittedValidation, MetalSharedFrameError> {
        remaining(deadline, canceled)?;
        let mut encoder = self.validator.device.create_command_encoder(&Default::default());
        let (output, status) = self.record_validation(source, handle, mode, &mut encoder);
        remaining(deadline, canceled)?;
        let submission = self.validator.queue.submit([encoder.finish()]);
        Ok(SubmittedValidation { submission, output, status, retained_bytes })
    }

    fn record_validation(
        &self,
        source: wgpu::Texture,
        handle: GpuColorFrameHandle,
        mode: usize,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
    ) -> (
        GpuColorFrameResource<GpuColorFrameWgpuResource>,
        MetalValidationStatus,
    ) {
        let input = source.create_view(&Default::default());
        self.validator.record(
            wgpu::BindingResource::TextureView(&input),
            handle,
            mode,
            encoder,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color_frame::{
        ColorFrameDomain, ColorFrameEncoding, ColorFrameSpace, GpuColorFrameTextureFormat,
    };
    use crate::shared_frame_validation::alpha_pipeline;
    use crate::{GpuColorFrameIdAllocator, GpuContext};
    use mondrian_core::WorkingColorSpace;
    use std::{
        sync::{atomic::Ordering, mpsc, Arc},
        time::Duration,
    };

    #[tokio::test]
    #[ignore = "requires a Metal wgpu device"]
    async fn early_stop_retires_validation_after_its_submission() {
        let context = GpuContext::new().await.unwrap();
        let admission = MetalSharedFrameAdmission::new(&context.device, &context.queue).unwrap();
        let extent = wgpu::Extent3d { width: 2, height: 3, depth_or_array_layers: 1 };
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        let deadline = || Instant::now() + Duration::from_secs(6);
        let mut submit = |admission: &MetalSharedFrameAdmission| {
            let source = context.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Metal validation retirement input"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let handle = GpuColorFrameHandle::new(
                ids.allocate().unwrap(),
                crate::ColorFrameDescriptor {
                    width: extent.width,
                    height: extent.height,
                    color_space: ColorFrameSpace::Working(WorkingColorSpace::LinearRec709),
                    domain: ColorFrameDomain::Working,
                    encoding: ColorFrameEncoding::LinearFloat,
                    residency: crate::ColorFrameResidency::Gpu,
                    alpha: ColorFrameAlpha::StraightFloat,
                },
                GpuColorFrameTextureFormat::Rgba32Float,
                "Metal validation retirement output",
            )
            .unwrap();
            let charge = MetalSharedFrameAdmission::required_bytes(&handle).unwrap()
                + u64::from(extent.width * extent.height)
                    * u64::from(GpuColorFrameTextureFormat::Rgba32Float.bytes_per_pixel());
            let mode = alpha_pipeline(
                (
                    ColorFrameAlpha::StraightFloat,
                    EffectAlphaMaterializationAdmission::Preserve,
                ),
                ColorFrameAlpha::StraightFloat,
            )
            .unwrap();
            admission
                .submit_validation(source, handle, mode, charge, deadline(), &mut || false)
                .unwrap()
        };
        let observe = |submission| {
            context
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(Duration::from_secs(6)),
                })
                .unwrap();
        };

        let first = submit(&admission);
        let charge = first.retained_bytes;
        let Err(MetalSharedFrameError::UnsettledSubmission { submission, reason }) =
            admission.validator.finish(first, deadline(), &mut || true)
        else {
            panic!("cancel after submission must leave an outstanding validation");
        };
        assert!(matches!(*reason, MetalSharedFrameError::Canceled));
        assert_eq!(
            admission.validator.retiring_bytes.load(Ordering::Acquire),
            charge
        );
        observe(submission);
        admission.poll_retirement().unwrap();
        assert_eq!(
            admission.validator.retiring_bytes.load(Ordering::Acquire),
            0
        );

        let retry = submit(&admission);
        assert!(admission.validator.finish(retry, deadline(), &mut || false).is_ok());

        let timed_out = submit(&admission);
        let charge = timed_out.retained_bytes;
        let expired = Instant::now();
        let Err(MetalSharedFrameError::UnsettledSubmission { submission, reason }) =
            admission.validator.finish(timed_out, expired, &mut || false)
        else {
            panic!("deadline after submission must leave an outstanding validation");
        };
        assert!(matches!(*reason, MetalSharedFrameError::DeadlineExceeded));
        let retiring_bytes = Arc::clone(&admission.validator.retiring_bytes);
        drop(admission);
        assert_eq!(retiring_bytes.load(Ordering::Acquire), charge);
        observe(submission);
        assert_eq!(retiring_bytes.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    #[ignore = "requires a Metal wgpu device"]
    async fn inline_validation_checks_status_before_publishing() {
        let context = GpuContext::new().await.unwrap();
        let admission = MetalSharedFrameAdmission::new(&context.device, &context.queue).unwrap();
        let extent = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        for accepted in [true, false] {
            let color = [0.125_f32, 0.25, 0.5, if accepted { 0.5 } else { 1.5 }];
            let source = context.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("inline Metal validation input"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            context.queue.write_texture(
                source.as_image_copy(),
                bytemuck::bytes_of(&color),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: None,
                    rows_per_image: None,
                },
                extent,
            );
            let handle = GpuColorFrameHandle::new(
                ids.allocate().unwrap(),
                crate::ColorFrameDescriptor {
                    width: extent.width,
                    height: extent.height,
                    color_space: ColorFrameSpace::Working(WorkingColorSpace::LinearRec709),
                    domain: ColorFrameDomain::Working,
                    encoding: ColorFrameEncoding::LinearFloat,
                    residency: crate::ColorFrameResidency::Gpu,
                    alpha: ColorFrameAlpha::StraightCoverage,
                },
                GpuColorFrameTextureFormat::Rgba32Float,
                "inline Metal validation output",
            )
            .unwrap();
            let mut encoder = context.device.create_command_encoder(&Default::default());
            let mode = alpha_pipeline(
                (
                    ColorFrameAlpha::StraightCoverage,
                    EffectAlphaMaterializationAdmission::Preserve,
                ),
                ColorFrameAlpha::StraightCoverage,
            )
            .unwrap();
            let (output, status) =
                admission.record_validation(source, handle.clone(), mode, &mut encoder);

            // The same encoder's next consumer sees normalized pixels or safe zeros.
            let readback_plan =
                crate::GpuColorFrameReadbackPlan::encoded_rgba32float(handle).unwrap();
            let readback = crate::GpuColorFrameReadback::record_copy(
                &context.device,
                &mut encoder,
                &readback_plan,
                &output,
            )
            .unwrap();
            let (pixels_tx, pixels_rx) = mpsc::channel();
            encoder.map_buffer_on_submit(&readback, wgpu::MapMode::Read, .., move |result| {
                let _ = pixels_tx.send(result);
            });
            let submission_index = context.queue.submit([encoder.finish()]);
            let (status_tx, status_rx) = mpsc::channel();
            context.queue.on_submitted_work_done(move || {
                let _ = status_tx.send(status.complete());
            });
            context
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission_index),
                    timeout: Some(Duration::from_secs(6)),
                })
                .unwrap();
            let status = status_rx.try_recv().unwrap();
            pixels_rx.try_recv().unwrap().unwrap();
            let pixels = readback_plan
                .unpack_mapped_rgba32float(&readback.slice(..).get_mapped_range().unwrap())
                .unwrap();
            readback.unmap();
            if accepted {
                status.unwrap();
                assert_eq!(pixels, color);
            } else {
                assert!(matches!(status, Err(MetalSharedFrameError::InvalidSamples)));
                assert_eq!(pixels, [0.0; 4]);
            }
        }
    }
}
