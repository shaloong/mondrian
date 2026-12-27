//! Admit an immutable, returned D3D11 texture on the consuming DX12 device.

use std::{num::NonZeroU64, time::Instant};

use mondrian_effects::{
    EffectAlphaMaterializationAdmission, EffectGpuFrameDevice, EffectGpuFrontierFrame,
};
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};

use crate::{
    color_frame::{
        ColorFrameAlpha, GpuColorFrameHandle, GpuColorFrameResource, GpuColorFrameWgpuResource,
    },
    context::VulkanShaderAcquire,
    gpu_command::GpuCommandEncoder,
    native_video::NativeVideoAdapterLuid,
    shared_frame_validation::{
        frontier_alpha, remaining, SharedFrameError, SharedFrameValidationStatus,
        SharedFrameValidator, SubmittedValidation,
    },
    vulkan_shared_frame::VulkanSharedFrameAdmission,
};

/// The original DX12 objects for one completed output grant.
pub struct Dx12SharedFrameSource {
    pub(super) texture: ID3D12Resource,
    pub(super) fence: ID3D12Fence,
    // Release the texture and fence before the last wgpu device owner.
    pub(super) device: wgpu::Device,
    pub(super) allocation_bytes: u64,
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(crate) struct Dx12SharedFrameAdmission {
    validator: SharedFrameValidator,
    adapter_luid: NonZeroU64,
}

impl Dx12SharedFrameAdmission {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, SharedFrameError> {
        // SAFETY: these guards only inspect COM identities of live HAL objects.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
            .ok_or(SharedFrameError::DeviceMismatch)?;
        let queue_hal = unsafe { queue.as_hal::<wgpu::hal::api::Dx12>() }
            .ok_or(SharedFrameError::DeviceMismatch)?;
        if hal.raw_queue() != queue_hal.as_raw() {
            return Err(SharedFrameError::DeviceMismatch);
        }
        // SAFETY: the guard keeps the device alive through the metadata query.
        let luid =
            NativeVideoAdapterLuid::from_windows(unsafe { hal.raw_device().GetAdapterLuid() });
        let adapter_luid =
            NonZeroU64::new(luid.as_u64()).ok_or(SharedFrameError::DeviceMismatch)?;
        drop(queue_hal);
        drop(hal);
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
            adapter_luid,
        })
    }

    fn prepare(
        &self,
        frame: EffectGpuFrontierFrame,
        handle: &GpuColorFrameHandle,
        granted_bytes: u64,
    ) -> Result<(wgpu::Texture, usize, u64), SharedFrameError> {
        if frame.request().device()
            != (EffectGpuFrameDevice::Dx12 { adapter_luid: self.adapter_luid })
        {
            return Err(SharedFrameError::DeviceMismatch);
        }
        let alpha = frontier_alpha(&frame, handle)?;
        let bytes = frame.retained_bytes() as u64;
        let source = frame.into_payload().ok_or(SharedFrameError::ImportFailed)?;
        self.prepare_source(source, handle, alpha, bytes, granted_bytes)
    }

    fn prepare_source(
        &self,
        source: Dx12SharedFrameSource,
        handle: &GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        admitted_bytes: u64,
        granted_bytes: u64,
    ) -> Result<(wgpu::Texture, usize, u64), SharedFrameError> {
        let device = &self.validator.device;
        if &source.device != device {
            return Err(SharedFrameError::DeviceMismatch);
        }
        // SAFETY: querying the retained fence neither waits nor submits to the GPU.
        match unsafe { source.fence.GetCompletedValue() } {
            1 => {}
            u64::MAX => return Err(SharedFrameError::Dx12DeviceRemoved),
            completed => return Err(SharedFrameError::Dx12Unreturned { completed }),
        }
        let descriptor = handle.descriptor();
        if descriptor.width != source.width
            || descriptor.height != source.height
            || admitted_bytes != source.allocation_bytes
        {
            return Err(SharedFrameError::LayoutMismatch);
        }
        let (mode, retained_bytes) =
            self.validator.prepare(handle, alpha, granted_bytes, admitted_bytes)?;
        let extent = wgpu::Extent3d {
            width: source.width,
            height: source.height,
            depth_or_array_layers: 1,
        };
        let format = wgpu::TextureFormat::Rgba32Float;
        // SAFETY: the original allocator validated this resource's shape, format,
        // sample count and exact device before lending it to the producer.
        let texture = unsafe {
            wgpu::hal::dx12::Device::texture_from_raw(
                source.texture,
                format,
                wgpu::TextureDimension::D2,
                extent,
                1,
                1,
            )
        };
        // SAFETY: the typed source proves exclusive, initialized COMMON contents
        // and the producer's original fence has completed. The pinned DX12 HAL
        // maps PRESENT to COMMON without treating the contents as uninitialized.
        let texture = unsafe {
            device.create_texture_from_hal::<wgpu::hal::api::Dx12>(
                texture,
                &wgpu::TextureDescriptor {
                    label: Some("returned DX12 Float32 texture"),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::wgt::TextureUses::PRESENT,
            )
        };
        Ok((texture, mode, retained_bytes))
    }

    fn record(
        &self,
        prepared: (wgpu::Texture, usize, u64),
        handle: GpuColorFrameHandle,
        encoder: &mut dyn GpuCommandEncoder,
    ) -> (
        GpuColorFrameResource<GpuColorFrameWgpuResource>,
        SharedFrameValidationStatus,
    ) {
        let (texture, mode, _) = prepared;
        let view = texture.create_view(&Default::default());
        self.validator.record(
            wgpu::BindingResource::TextureView(&view),
            handle,
            mode,
            encoder,
        )
    }

    fn admit_frontier(
        &self,
        frame: EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        granted_bytes: u64,
        deadline: Instant,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, SharedFrameError> {
        remaining(deadline, &mut canceled)?;
        self.validator.poll_retirement()?;
        let prepared = self.prepare(frame, &handle, granted_bytes)?;
        remaining(deadline, &mut canceled)?;
        let retained_bytes = prepared.2;
        let mut encoder = self.validator.device.create_command_encoder(&Default::default());
        let (output, status) = self.record(prepared, handle, &mut encoder);
        let submission = self.validator.queue.submit([encoder.finish()]);
        self.validator.finish(
            SubmittedValidation { submission, output, status, retained_bytes },
            deadline,
            &mut canceled,
        )
    }
}

pub(crate) enum WindowsDeviceFrontierAdmission {
    Vulkan(VulkanSharedFrameAdmission),
    Dx12(Dx12SharedFrameAdmission),
}

impl WindowsDeviceFrontierAdmission {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, SharedFrameError> {
        // SAFETY: inspect the backend once when creating the admission owner.
        if unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }.is_some() {
            Dx12SharedFrameAdmission::new(device, queue).map(Self::Dx12)
        } else {
            VulkanSharedFrameAdmission::new(device, queue).map(Self::Vulkan)
        }
    }

    pub(crate) fn poll_retirement(&self) -> Result<(), SharedFrameError> {
        match self {
            Self::Vulkan(admission) => admission.poll_retirement(),
            Self::Dx12(admission) => admission.validator.poll_retirement(),
        }
    }

    pub(crate) fn required_bytes(handle: &GpuColorFrameHandle) -> Option<u64> {
        SharedFrameValidator::required_bytes(handle)
    }

    pub(crate) fn admit_frontier(
        &mut self,
        frame: EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        granted_bytes: u64,
        deadline: Instant,
        canceled: impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, SharedFrameError> {
        match self {
            Self::Vulkan(admission) => {
                admission.admit_frontier(frame, handle, granted_bytes, deadline, canceled)
            }
            Self::Dx12(admission) => {
                admission.admit_frontier(frame, handle, granted_bytes, deadline, canceled)
            }
        }
    }

    pub(crate) fn record_frontier(
        &self,
        frame: EffectGpuFrontierFrame,
        handle: GpuColorFrameHandle,
        encoder: &mut dyn GpuCommandEncoder,
    ) -> Result<
        (
            GpuColorFrameResource<GpuColorFrameWgpuResource>,
            SharedFrameValidationStatus,
            Option<VulkanShaderAcquire>,
        ),
        SharedFrameError,
    > {
        match self {
            Self::Vulkan(admission) => admission
                .record_frontier(frame, handle, encoder)
                .map(|(output, status, acquire)| (output, status, Some(acquire))),
            Self::Dx12(admission) => {
                let prepared = admission.prepare(frame, &handle, u64::MAX)?;
                let (output, status) = admission.record(prepared, handle, encoder);
                Ok((output, status, None))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dx12_shared_output::Dx12OutputAllocator;
    use crate::{
        ColorFrameDescriptor, ColorFrameDomain, ColorFrameEncoding, ColorFrameResidency,
        ColorFrameSpace, GpuColorFrameIdAllocator, GpuColorFrameReadback,
        GpuColorFrameReadbackPlan, GpuColorFrameTextureFormat, GpuContext,
    };
    use mondrian_core::WorkingColorSpace;
    use std::{
        os::windows::io::AsRawHandle,
        sync::{mpsc, Arc},
        thread,
        time::Duration,
    };
    use windows::{
        core::Interface,
        Win32::{
            Foundation::{HANDLE, HMODULE},
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                Direct3D11::{
                    D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext,
                    ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D, D3D11_CREATE_DEVICE_FLAG,
                    D3D11_SDK_VERSION,
                },
                Dxgi::IDXGIAdapter,
            },
        },
    };

    const WIDTH: u32 = 67;
    const HEIGHT: u32 = 23;
    const TIMEOUT: Duration = Duration::from_secs(6);

    fn share(
        gpu: &GpuContext,
        allocator: &Arc<Dx12OutputAllocator>,
        data: &[[f32; 4]],
        fence_value: u64,
    ) -> (Dx12SharedFrameSource, u64) {
        let adapter: IDXGIAdapter = unsafe { gpu.adapter.as_hal::<wgpu::hal::api::Dx12>() }
            .unwrap()
            .raw_adapter()
            .cast()
            .unwrap();
        let plan = allocator.plan(WIDTH, HEIGHT).unwrap();
        let planned = plan.allocation_bytes();
        let loan = plan.allocate(planned).unwrap();
        assert_eq!(loan.allocation_bytes(), planned);
        let [texture, fence] = loan.handles();
        assert_eq!(data.len(), (WIDTH * HEIGHT) as usize);
        // The input is the complete packed raster and the producer uses
        // its own D3D11 device on the same adapter.
        unsafe {
            let mut producer: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut producer),
                None,
                Some(&mut context),
            )
            .unwrap();
            let producer: ID3D11Device5 = producer.unwrap().cast().unwrap();
            let context: ID3D11DeviceContext4 = context.unwrap().cast().unwrap();
            let texture: ID3D11Texture2D =
                producer.OpenSharedResource1(HANDLE(texture.as_raw_handle())).unwrap();
            let stride = WIDTH * 16;
            context.UpdateSubresource(
                &texture,
                0,
                None,
                data.as_ptr().cast(),
                stride,
                stride * HEIGHT,
            );
            let mut returned: Option<ID3D11Fence> = None;
            producer.OpenSharedFence(HANDLE(fence.as_raw_handle()), &mut returned).unwrap();
            let returned = returned.unwrap();
            context.Signal(&returned, fence_value).unwrap();
            context.Flush();
            let deadline = Instant::now() + TIMEOUT;
            while returned.GetCompletedValue() != fence_value {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            // The only writer stopped; use a wrong value in one case to
            // independently exercise admission's check of the original fence.
            (loan.into_returned(), planned)
        }
    }

    #[test]
    #[ignore = "requires the real Windows DX12 adapter and D3D11 Float32 texture sharing"]
    fn dx12_admits_only_the_original_returned_float_texture() {
        let gpu = pollster::block_on(GpuContext::new()).unwrap();
        let WindowsDeviceFrontierAdmission::Dx12(admission) =
            WindowsDeviceFrontierAdmission::new(&gpu.device, &gpu.queue).unwrap()
        else {
            panic!("real DX12 device selected for the texture test");
        };
        let allocator = Arc::new(Dx12OutputAllocator::new(&gpu.device, &gpu.adapter).unwrap());
        let plan = allocator.plan(WIDTH, HEIGHT).unwrap();
        let bytes = plan.allocation_bytes();
        assert!(matches!(
            plan.allocate(bytes - 1),
            Err(SharedFrameError::GrantExceeded { required_bytes }) if required_bytes == bytes
        ));
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        let handle = GpuColorFrameHandle::new(
            ids.allocate().unwrap(),
            ColorFrameDescriptor {
                width: WIDTH,
                height: HEIGHT,
                color_space: ColorFrameSpace::Working(WorkingColorSpace::LinearRec709),
                domain: ColorFrameDomain::Effect,
                encoding: ColorFrameEncoding::LinearFloat,
                residency: ColorFrameResidency::Gpu,
                alpha: ColorFrameAlpha::StraightFloat,
            },
            GpuColorFrameTextureFormat::Rgba32Float,
            "test D3D11 shared input",
        )
        .unwrap();
        let policy = (
            ColorFrameAlpha::StraightFloat,
            EffectAlphaMaterializationAdmission::Preserve,
        );
        let data: Vec<[f32; 4]> = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| [x as f32 / 128., -(y as f32) / 64., 2.5, 0.25]))
            .collect();
        let grant = SharedFrameValidator::required_bytes(&handle).unwrap();
        let (wrong, bytes) = share(&gpu, &allocator, &data, 2);
        assert!(matches!(
            admission.prepare_source(wrong, &handle, policy, bytes, grant),
            Err(SharedFrameError::Dx12Unreturned { completed: 2 })
        ));
        let (valid, bytes) = share(&gpu, &allocator, &data, 1);
        assert!(matches!(
            admission.prepare_source(valid, &handle, policy, bytes - 1, grant),
            Err(SharedFrameError::LayoutMismatch)
        ));
        for invalid in [false, true] {
            let mut pixels = data.clone();
            if invalid {
                pixels[WIDTH as usize][2] = f32::INFINITY;
            }
            let (source, bytes) = share(&gpu, &allocator, &pixels, 1);
            let prepared = admission.prepare_source(source, &handle, policy, bytes, grant).unwrap();
            assert_eq!(prepared.2, grant + bytes);
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let (graph_texture, status) = admission.record(prepared, handle.clone(), &mut encoder);
            let plan = GpuColorFrameReadbackPlan::encoded_rgba32float(handle.clone()).unwrap();
            let readback = GpuColorFrameReadback::record_copy(
                &gpu.device,
                &mut encoder,
                &plan,
                &graph_texture,
            )
            .unwrap();
            let submission = gpu.queue.submit([encoder.finish()]);
            let slice = readback.slice(..);
            let (send, receive) = mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                send.send(result).unwrap()
            });
            gpu.device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(TIMEOUT),
                })
                .unwrap();
            receive.recv_timeout(TIMEOUT).unwrap().unwrap();
            if invalid {
                assert!(matches!(
                    status.complete(),
                    Err(SharedFrameError::InvalidSamples)
                ));
            } else {
                status.complete().unwrap();
                let pixels =
                    plan.unpack_mapped_rgba32float(&slice.get_mapped_range().unwrap()).unwrap();
                let expected = data.chunks_exact(WIDTH as usize).rev().flatten().flatten();
                assert!(pixels.iter().map(|v| v.to_bits()).eq(expected.map(|v| v.to_bits())));
            }
            readback.unmap();
        }
    }
}
