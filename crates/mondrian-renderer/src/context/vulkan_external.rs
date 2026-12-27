//! Export capability for storage buffers and binary semaphores on the renderer's Vulkan device.

use ash::vk;
use std::ffi::CStr;

mod release_queue;
mod storage;
pub use release_queue::{
    VulkanReleasedStorage, VulkanStorageReleaseQueue, VulkanStorageReleaseReservation,
};
pub(crate) use storage::VulkanShaderAcquire;
pub use storage::{
    VulkanOpaqueStorage, VulkanOpaqueStorageAllocator, VulkanOpaqueStorageError,
    VulkanOpaqueStoragePlan,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VulkanOpaqueHandleKind {
    Fd,
    Win32Nt,
}

/// Read-only facts about the logical device. Allocations and submissions must
/// still use the device that was queried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VulkanOpaqueBufferExport {
    pub handle_kind: VulkanOpaqueHandleKind,
    pub device_uuid: [u8; 16],
    pub driver_uuid: Option<[u8; 16]>,
    pub requires_dedicated_allocation: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VulkanOpaqueBufferExportUnavailable {
    #[error("the render device is not Vulkan")]
    NotVulkan,
    #[error("the render device does not support Vulkan 1.1 external capability queries")]
    ApiVersion,
    #[error("the logical device has not enabled the opaque memory and semaphore extensions")]
    DeviceExtensions,
    #[error("storage buffer memory cannot be exported with the platform opaque handle")]
    StorageBuffer,
    #[error("a binary semaphore cannot be exported with the platform opaque handle")]
    BinarySemaphore,
    #[error("the physical device did not report a device UUID")]
    Identity,
}

#[cfg(target_os = "linux")]
pub(super) const OPAQUE_EXTENSIONS: [&CStr; 2] = [
    ash::khr::external_memory_fd::NAME,
    ash::khr::external_semaphore_fd::NAME,
];
#[cfg(target_os = "windows")]
pub(super) const OPAQUE_EXTENSIONS: [&CStr; 2] = [
    ash::khr::external_memory_win32::NAME,
    ash::khr::external_semaphore_win32::NAME,
];

#[cfg(target_os = "linux")]
const OPAQUE: (
    VulkanOpaqueHandleKind,
    vk::ExternalMemoryHandleTypeFlags,
    vk::ExternalSemaphoreHandleTypeFlags,
) = (
    VulkanOpaqueHandleKind::Fd,
    vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD,
    vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD,
);
#[cfg(target_os = "windows")]
const OPAQUE: (
    VulkanOpaqueHandleKind,
    vk::ExternalMemoryHandleTypeFlags,
    vk::ExternalSemaphoreHandleTypeFlags,
) = (
    VulkanOpaqueHandleKind::Win32Nt,
    vk::ExternalMemoryHandleTypeFlags::OPAQUE_WIN32,
    vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_WIN32,
);

/// The physical device must belong to the supplied instance.
pub(super) unsafe fn supports_external_queries(
    instance: &wgpu::hal::vulkan::InstanceShared,
    physical: vk::PhysicalDevice,
) -> bool {
    // SAFETY: callers borrow both Vulkan handles from the same live adapter or device.
    instance.instance_api_version() >= vk::API_VERSION_1_1
        && unsafe { instance.raw_instance().get_physical_device_properties(physical) }.api_version
            >= vk::API_VERSION_1_1
}

/// Require the actual logical device's extensions and the exact storage buffer
/// and binary semaphore export properties.
pub fn vulkan_opaque_buffer_export(
    device: &wgpu::Device,
) -> Result<VulkanOpaqueBufferExport, VulkanOpaqueBufferExportUnavailable> {
    // SAFETY: the guard only borrows Vulkan objects for read-only queries.
    let hal = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }
        .ok_or(VulkanOpaqueBufferExportUnavailable::NotVulkan)?;
    opaque_buffer_export(&hal)
}

pub(crate) fn opaque_buffer_export(
    hal: &wgpu::hal::vulkan::Device,
) -> Result<VulkanOpaqueBufferExport, VulkanOpaqueBufferExportUnavailable> {
    use VulkanOpaqueBufferExportUnavailable as Unavailable;

    if !OPAQUE_EXTENSIONS
        .iter()
        .all(|name| hal.enabled_device_extensions().contains(name))
    {
        return Err(Unavailable::DeviceExtensions);
    }
    let shared = hal.shared_instance();
    let physical = hal.raw_physical_device();
    // SAFETY: the physical device and shared instance came from this HAL device.
    if !unsafe { supports_external_queries(shared, physical) } {
        return Err(Unavailable::ApiVersion);
    }
    let instance = shared.raw_instance();
    let (handle_kind, memory_type, semaphore_type) = OPAQUE;

    let info = vk::PhysicalDeviceExternalBufferInfo::default()
        .usage(vk::BufferUsageFlags::STORAGE_BUFFER)
        .handle_type(memory_type);
    let mut buffer = vk::ExternalBufferProperties::default();
    // SAFETY: Vulkan 1.1 is active and the typed output is valid through the call.
    unsafe {
        instance.get_physical_device_external_buffer_properties(physical, &info, &mut buffer)
    };
    let memory = buffer.external_memory_properties;
    if !memory
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
        || !memory.compatible_handle_types.contains(memory_type)
    {
        return Err(Unavailable::StorageBuffer);
    }

    // Omitting VkSemaphoreTypeCreateInfo queries a binary semaphore.
    let info = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(semaphore_type);
    let mut semaphore = vk::ExternalSemaphoreProperties::default();
    // SAFETY: same live physical device and Vulkan 1.1 proof as above.
    unsafe {
        instance.get_physical_device_external_semaphore_properties(physical, &info, &mut semaphore)
    };
    if !semaphore
        .external_semaphore_features
        .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
        || !semaphore.compatible_handle_types.contains(semaphore_type)
    {
        return Err(Unavailable::BinarySemaphore);
    }

    let mut identity = vk::PhysicalDeviceIDProperties::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut identity);
    // SAFETY: the output chain has one live, correctly typed Vulkan 1.1 node.
    unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
    if identity.device_uuid == [0; 16] {
        return Err(Unavailable::Identity);
    }
    Ok(VulkanOpaqueBufferExport {
        handle_kind,
        device_uuid: identity.device_uuid,
        driver_uuid: (identity.driver_uuid != [0; 16]).then_some(identity.driver_uuid),
        requires_dedicated_allocation: memory
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a physical Vulkan device supporting opaque buffer and semaphore export"]
    fn renderer_vulkan_device_exports_opaque_buffer_and_semaphore() {
        let gpu = pollster::block_on(crate::context::GpuContext::new()).unwrap();
        assert_eq!(gpu.adapter.get_info().backend, wgpu::Backend::Vulkan);
        let allocator = VulkanOpaqueStorageAllocator::new(&gpu.device).unwrap();
        let capability = allocator.capability();
        assert_eq!(capability.handle_kind, OPAQUE.0);
        assert!(
            capability.driver_uuid.is_some(),
            "the qualification driver reports its UUID"
        );

        let bytes = 4096 + 16;
        let plan = allocator.plan(bytes).unwrap();
        let physical_bytes = plan.required_bytes();
        assert!(physical_bytes >= bytes);
        assert!(matches!(
            plan.allocate(physical_bytes - 1),
            Err(VulkanOpaqueStorageError::Budget { required, available })
                if required == physical_bytes && available == physical_bytes - 1
        ));

        let plan = allocator.plan(bytes).unwrap();
        let physical_bytes = plan.required_bytes();
        let storage = plan.allocate(physical_bytes).unwrap();
        assert_eq!(physical_bytes, storage.allocation_bytes());
        // SAFETY: the test closes both exported handles before dropping storage.
        // Neither the local nor any external queue uses this allocation.
        let handles = unsafe { storage.export_handles() }.unwrap();
        drop(handles);
        eprintln!("renderer opaque export: {capability:?}, physical bytes={physical_bytes}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires the ordinary DX12 renderer device"]
    fn renderer_dx12_device_cannot_offer_a_vulkan_export() {
        let gpu = pollster::block_on(crate::context::GpuContext::new()).unwrap();
        assert_eq!(gpu.adapter.get_info().backend, wgpu::Backend::Dx12);
        assert_eq!(
            vulkan_opaque_buffer_export(&gpu.device),
            Err(VulkanOpaqueBufferExportUnavailable::NotVulkan),
        );
    }
}
