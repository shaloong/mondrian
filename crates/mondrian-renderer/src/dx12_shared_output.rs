//! Renderer-owned allocation and grant for a DX12 native effect output.

use std::{
    num::NonZeroU64,
    os::windows::io::{BorrowedHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
};

use parking_lot::Mutex;
use windows::{
    core::{Interface, PCWSTR},
    Win32::{
        Foundation::{GENERIC_ALL, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
                D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_FLAG, D3D11_RESOURCE_MISC_SHARED,
                D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DEFAULT,
            },
            Direct3D12::{
                ID3D12Device, ID3D12Fence, ID3D12Resource, D3D12_FENCE_FLAG_SHARED,
                D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
                D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, D3D12_TEXTURE_LAYOUT_UNKNOWN,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC},
                IDXGIAdapter, IDXGIResource1, DXGI_SHARED_RESOURCE_READ,
                DXGI_SHARED_RESOURCE_WRITE,
            },
        },
    },
};

use crate::{
    dx12_shared_frame::Dx12SharedFrameSource, native_video::NativeVideoAdapterLuid,
    shared_frame_validation::SharedFrameError,
};

/// D3D11 sharing resources on the exact DXGI adapter of the DX12 renderer.
pub struct Dx12OutputAllocator {
    renderer: ID3D12Device,
    sharing_context: Mutex<ID3D11DeviceContext>,
    sharing: ID3D11Device,
    // Release the native interfaces before the last wgpu device owner.
    device: wgpu::Device,
    adapter_luid: NonZeroU64,
}

impl Dx12OutputAllocator {
    /// The adapter must identify the GPU used to create the consuming device.
    pub fn new(device: &wgpu::Device, adapter: &wgpu::Adapter) -> Result<Self, SharedFrameError> {
        // SAFETY: the guards keep HAL objects live while we retain their native
        // device/adapter interfaces. Neither resource is scheduled or mutated.
        let rendering = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
            .ok_or(SharedFrameError::DeviceMismatch)?;
        let active = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() }
            .ok_or(SharedFrameError::DeviceMismatch)?;
        let renderer = rendering.raw_device().clone();
        let native_adapter: IDXGIAdapter = active
            .raw_adapter()
            .cast()
            .map_err(|error| dx12_error("get DXGI adapter", error))?;
        let renderer_luid =
            NativeVideoAdapterLuid::from_windows(unsafe { renderer.GetAdapterLuid() });
        let adapter_desc = unsafe { native_adapter.GetDesc() }
            .map_err(|error| dx12_error("read DXGI adapter", error))?;
        if NativeVideoAdapterLuid::from_windows(adapter_desc.AdapterLuid) != renderer_luid {
            return Err(SharedFrameError::DeviceMismatch);
        }
        let adapter_luid =
            NonZeroU64::new(renderer_luid.as_u64()).ok_or(SharedFrameError::DeviceMismatch)?;
        drop(active);
        drop(rendering);

        let mut sharing = None;
        let mut sharing_context = None;
        // SAFETY: the exact adapter is retained by the caller for this call.
        // The private immediate context is used only under its mutex to retire
        // deferred allocation references. It never records rendering commands.
        unsafe {
            D3D11CreateDevice(
                &native_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut sharing),
                None,
                Some(&mut sharing_context),
            )
        }
        .map_err(|error| dx12_error("open D3D11 sharing device", error))?;
        Ok(Self {
            device: device.clone(),
            renderer,
            sharing_context: Mutex::new(sharing_context.ok_or(SharedFrameError::ImportFailed)?),
            sharing: sharing.ok_or(SharedFrameError::ImportFailed)?,
            adapter_luid,
        })
    }

    fn allocate_shared_texture(
        &self,
        native: &D3D11_TEXTURE2D_DESC,
    ) -> Result<(OwnedHandle, ID3D12Resource), SharedFrameError> {
        let context = self.sharing_context.lock();
        let exported = (|| {
            let mut sharing: Option<ID3D11Texture2D> = None;
            // SAFETY: the descriptor was sized on the matching adapter; the
            // worker will initialize every pixel before the renderer can read it.
            unsafe { self.sharing.CreateTexture2D(native, None, Some(&mut sharing)) }
                .map_err(|error| dx12_error("allocate D3D11 output", error))?;
            let sharing: IDXGIResource1 = sharing
                .ok_or(SharedFrameError::ImportFailed)?
                .cast()
                .map_err(|error| dx12_error("get shared resource", error))?;
            // SAFETY: the returned private NT handle owns one reference. It is
            // non-inheritable; the parent can duplicate it into the exact worker.
            let handle = unsafe {
                sharing.CreateSharedHandle(
                    None,
                    (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0,
                    PCWSTR::null(),
                )
            }
            .map_err(|error| dx12_error("share output texture", error))?;
            let texture_handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: the original texture handle remains live for this import.
            unsafe { self.renderer.OpenSharedHandle(handle, &mut texture) }
                .map_err(|error| dx12_error("open output on consuming DX12 device", error))?;
            Ok((
                texture_handle,
                texture.ok_or(SharedFrameError::ImportFailed)?,
            ))
        })();
        // D3D11 defers destruction after releasing the last local reference.
        // Commit that retirement on every path before issuing another loan.
        // The NT handle and DX12 view still own the shared backing on success.
        // SAFETY: this is the only use of this private immediate context. The
        // mutex serializes it across allocations on this renderer generation.
        unsafe { context.Flush() };
        exported
    }

    pub fn adapter_luid(&self) -> NonZeroU64 {
        self.adapter_luid
    }

    /// Query the device without allocating any frame surfaces or handles.
    pub fn plan(
        self: &Arc<Self>,
        width: u32,
        height: u32,
    ) -> Result<Dx12OutputPlan, SharedFrameError> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(SharedFrameError::LayoutMismatch);
        }
        let native = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        let allocation_bytes = allocation_bytes(&self.renderer, &native, width, height)?;
        Ok(Dx12OutputPlan {
            owner: Arc::clone(self),
            width,
            height,
            allocation_bytes,
        })
    }
}

/// A sized product output before a memory grant. Contains no frame backing.
pub struct Dx12OutputPlan {
    owner: Arc<Dx12OutputAllocator>,
    width: u32,
    height: u32,
    allocation_bytes: u64,
}

impl Dx12OutputPlan {
    pub fn allocation_bytes(&self) -> u64 {
        self.allocation_bytes
    }

    pub fn allocate(self, granted_bytes: u64) -> Result<Dx12OutputLoan, SharedFrameError> {
        if self.allocation_bytes > granted_bytes {
            return Err(SharedFrameError::GrantExceeded { required_bytes: self.allocation_bytes });
        }
        let native = D3D11_TEXTURE2D_DESC {
            Width: self.width,
            Height: self.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED).0 as u32,
        };
        let (texture_handle, texture) = self.owner.allocate_shared_texture(&native)?;
        // SAFETY: reading object metadata needs no GPU access or transition.
        let native = unsafe { texture.GetDesc() };
        let required = allocation_bytes(&self.owner.renderer, &native, self.width, self.height)?;
        if required > self.allocation_bytes {
            return Err(SharedFrameError::GrantExceeded { required_bytes: required });
        }

        // SAFETY: this is a new private fence with one future producer value.
        let fence: ID3D12Fence =
            unsafe { self.owner.renderer.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }
                .map_err(|error| dx12_error("create completion fence", error))?;
        // SAFETY: as above for the texture. The grant carries the exact pair.
        let handle = unsafe {
            self.owner
                .renderer
                .CreateSharedHandle(&fence, None, GENERIC_ALL.0, PCWSTR::null())
        }
        .map_err(|error| dx12_error("share completion fence", error))?;
        let returned_handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        Ok(Dx12OutputLoan {
            handles: [texture_handle, returned_handle],
            source: Dx12SharedFrameSource {
                device: self.owner.device.clone(),
                texture,
                fence,
                allocation_bytes: self.allocation_bytes,
                width: self.width,
                height: self.height,
            },
        })
    }
}

fn allocation_bytes(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    width: u32,
    height: u32,
) -> Result<u64, SharedFrameError> {
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Width != u64::from(width)
        || desc.Height != height
        || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1
        || desc.Format != DXGI_FORMAT_R32G32B32A32_FLOAT
        || desc.SampleDesc.Count != 1
        || desc.SampleDesc.Quality != 0
        || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return Err(SharedFrameError::LayoutMismatch);
    }
    // SAFETY: the descriptor is either a planned supported resource descriptor
    // on this device or the descriptor returned by its actual imported surface.
    let bytes = unsafe { device.GetResourceAllocationInfo(0, &[*desc]) }.SizeInBytes;
    let logical = u64::from(width) * u64::from(height) * 16;
    if bytes == u64::MAX || bytes < logical {
        return Err(SharedFrameError::LayoutMismatch);
    }
    Ok(bytes)
}

/// Owns one unreturned output and its handles; keep it until the producer
/// returns or its original process exits. It cannot be recycled for a new frame.
pub struct Dx12OutputLoan {
    handles: [OwnedHandle; 2],
    source: Dx12SharedFrameSource,
}

impl std::fmt::Debug for Dx12OutputLoan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dx12OutputLoan")
            .field("allocation_bytes", &self.source.allocation_bytes)
            .finish_non_exhaustive()
    }
}

impl Dx12OutputLoan {
    /// Texture handle first; completion fence second. The parent retains both.
    pub fn handles(&self) -> [BorrowedHandle<'_>; 2] {
        use std::os::windows::io::AsHandle;
        self.handles.each_ref().map(AsHandle::as_handle)
    }

    pub fn allocation_bytes(&self) -> u64 {
        self.source.allocation_bytes
    }

    /// Transfer the returned texture to the consuming renderer.
    ///
    /// # Safety
    ///
    /// The exact invocation must have returned initialized contents in DX12
    /// COMMON state and relinquished future access. The renderer independently
    /// verifies that the original fence is at value 1.
    pub unsafe fn into_returned(self) -> Dx12SharedFrameSource {
        self.source
    }
}

fn dx12_error(operation: &'static str, error: windows::core::Error) -> SharedFrameError {
    SharedFrameError::Dx12Import { operation, hresult: error.code().0 }
}
