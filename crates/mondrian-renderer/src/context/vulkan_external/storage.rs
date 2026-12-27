//! Device-owned storage for a packed GPU payload and its binary semaphore.

use super::{VulkanOpaqueBufferExport, VulkanOpaqueBufferExportUnavailable, OPAQUE};
use ash::vk;
use std::sync::Arc;

#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;
#[cfg(target_os = "linux")]
pub(super) use std::os::fd::OwnedFd as OwnedOpaqueHandle;
#[cfg(target_os = "windows")]
use std::os::windows::io::FromRawHandle;
#[cfg(target_os = "windows")]
pub(super) use std::os::windows::io::OwnedHandle as OwnedOpaqueHandle;

#[cfg(target_os = "linux")]
use ash::khr::{external_memory_fd as memory_export, external_semaphore_fd as semaphore_export};
#[cfg(target_os = "windows")]
use ash::khr::{
    external_memory_win32 as memory_export, external_semaphore_win32 as semaphore_export,
};

#[derive(Debug, thiserror::Error)]
pub enum VulkanOpaqueStorageError {
    #[error(transparent)]
    Unavailable(#[from] VulkanOpaqueBufferExportUnavailable),
    #[error("opaque storage size is outside the render device's storage limits")]
    Extent,
    #[error("opaque storage requires {required} bytes, but only {available} bytes were granted")]
    Budget { required: u64, available: u64 },
    #[error("opaque storage has no compatible device-local memory type")]
    MemoryType,
    #[error("opaque storage belongs to a different Vulkan device")]
    ReleaseDevice,
    #[error("opaque storage must be acquired on its original Vulkan device's wgpu queue")]
    AcquireQueue,
    #[error("Vulkan storage release queue is poisoned")]
    ReleasePoisoned,
    #[error("Vulkan storage release exceeded its deadline")]
    ReleaseDeadline,
    #[error("Vulkan {operation} failed: {status:?}")]
    Native {
        operation: &'static str,
        status: vk::Result,
    },
}

pub(super) fn native(
    operation: &'static str,
) -> impl FnOnce(vk::Result) -> VulkanOpaqueStorageError {
    move |status| VulkanOpaqueStorageError::Native { operation, status }
}

/// Allocates on the exact consumer device, independently of any foreign queue.
pub struct VulkanOpaqueStorageAllocator {
    // Keep wgpu's device resource alive until every raw Vulkan object is destroyed.
    // Device::destroy invalidates GPU work but does not drop the HAL device.
    device: wgpu::Device,
    raw: ash::Device,
    capability: VulkanOpaqueBufferExport,
    queue_family: u32,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    memory_export: memory_export::Device,
    semaphore_export: semaphore_export::Device,
}

impl VulkanOpaqueStorageAllocator {
    pub fn new(device: &wgpu::Device) -> Result<Arc<Self>, VulkanOpaqueStorageError> {
        // SAFETY: the guard retains the device during its Vulkan capability queries.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }
            .ok_or(VulkanOpaqueBufferExportUnavailable::NotVulkan)?;
        let capability = super::opaque_buffer_export(&hal)?;
        let instance = hal.shared_instance().raw_instance();
        // SAFETY: the physical device is borrowed from this same live HAL device.
        let memory_properties =
            unsafe { instance.get_physical_device_memory_properties(hal.raw_physical_device()) };
        let raw = hal.raw_device().clone();
        Ok(Arc::new(Self {
            device: device.clone(),
            capability,
            queue_family: hal.queue_family_index(),
            memory_properties,
            memory_export: memory_export::Device::new(instance, &raw),
            semaphore_export: semaphore_export::Device::new(instance, &raw),
            raw,
        }))
    }

    pub const fn capability(&self) -> VulkanOpaqueBufferExport {
        self.capability
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_device(&self, device: &wgpu::Device) -> bool {
        self.device == *device
    }

    pub(super) fn raw(&self) -> &ash::Device {
        &self.raw
    }

    /// Create an unbound buffer and query the physical allocation before the
    /// caller spends any of its GPU backing budget.
    pub fn plan(
        self: &Arc<Self>,
        logical_bytes: u64,
    ) -> Result<VulkanOpaqueStoragePlan, VulkanOpaqueStorageError> {
        let limits = self.device.limits();
        if logical_bytes == 0
            || logical_bytes > limits.max_buffer_size
            || logical_bytes > limits.max_storage_buffer_binding_size
        {
            return Err(VulkanOpaqueStorageError::Extent);
        }
        let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(OPAQUE.1);
        let info = vk::BufferCreateInfo::default()
            .size(logical_bytes)
            .usage(vk::BufferUsageFlags::STORAGE_BUFFER)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut external);
        // SAFETY: the constructor checked this device's exact buffer usage and handle type.
        let buffer =
            unsafe { self.raw.create_buffer(&info, None) }.map_err(native("create buffer"))?;
        let backing = Backing {
            allocator: Arc::clone(self),
            buffer,
            memory: vk::DeviceMemory::null(),
            semaphore: vk::Semaphore::null(),
        };

        let mut dedicated = vk::MemoryDedicatedRequirements::default();
        let mut requirements = vk::MemoryRequirements2::default().push_next(&mut dedicated);
        // SAFETY: the buffer belongs to this Vulkan 1.1 device. The output chain is live.
        unsafe {
            self.raw.get_buffer_memory_requirements2(
                &vk::BufferMemoryRequirementsInfo2::default().buffer(buffer),
                &mut requirements,
            )
        };
        let required = requirements.memory_requirements;
        let memory_type_index = (0..self.memory_properties.memory_type_count)
            .find(|index| {
                required.memory_type_bits & (1 << index) != 0
                    && self.memory_properties.memory_types[*index as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .ok_or(VulkanOpaqueStorageError::MemoryType)?;
        // The exported allocation must cover the whole storage binding.
        if required.size < logical_bytes {
            return Err(VulkanOpaqueStorageError::Extent);
        }
        Ok(VulkanOpaqueStoragePlan {
            backing,
            logical_bytes,
            allocation_bytes: required.size,
            memory_type_index,
            dedicated: self.capability.requires_dedicated_allocation
                || dedicated.requires_dedicated_allocation == vk::TRUE,
        })
    }
}

/// A physical allocation quote tied to the specific unbound buffer that was measured.
pub struct VulkanOpaqueStoragePlan {
    backing: Backing,
    logical_bytes: u64,
    allocation_bytes: u64,
    memory_type_index: u32,
    dedicated: bool,
}

impl VulkanOpaqueStoragePlan {
    pub(super) fn belongs_to(&self, allocator: &VulkanOpaqueStorageAllocator) -> bool {
        self.backing.allocator.device == allocator.device
    }

    pub const fn required_bytes(&self) -> u64 {
        self.allocation_bytes
    }

    pub fn allocate(
        self,
        max_physical_bytes: u64,
    ) -> Result<VulkanOpaqueStorage, VulkanOpaqueStorageError> {
        if self.allocation_bytes > max_physical_bytes {
            return Err(VulkanOpaqueStorageError::Budget {
                required: self.allocation_bytes,
                available: max_physical_bytes,
            });
        }
        let mut backing = self.backing;
        let raw = &backing.allocator.raw;
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(OPAQUE.1);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(backing.buffer);
        let mut allocation = vk::MemoryAllocateInfo::default()
            .allocation_size(self.allocation_bytes)
            .memory_type_index(self.memory_type_index)
            .push_next(&mut export);
        if self.dedicated {
            allocation = allocation.push_next(&mut dedicated);
        }
        // SAFETY: size, memory type and any dedicated requirement came from this buffer.
        backing.memory =
            unsafe { raw.allocate_memory(&allocation, None) }.map_err(native("allocate memory"))?;
        // SAFETY: this unbound buffer and allocation share the exact device and memory contract.
        unsafe { raw.bind_buffer_memory(backing.buffer, backing.memory, 0) }
            .map_err(native("bind buffer memory"))?;
        let mut semaphore = vk::ExportSemaphoreCreateInfo::default().handle_types(OPAQUE.2);
        // SAFETY: the allocator checked binary semaphore export for OPAQUE.2.
        backing.semaphore = unsafe {
            raw.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut semaphore),
                None,
            )
        }
        .map_err(native("create binary semaphore"))?;
        Ok(VulkanOpaqueStorage {
            backing,
            logical_bytes: self.logical_bytes,
            allocation_bytes: self.allocation_bytes,
            dedicated: self.dedicated,
        })
    }
}

/// Vulkan allocation and semaphore. The Rust owner retains the original Device.
pub struct VulkanOpaqueStorage {
    backing: Backing,
    logical_bytes: u64,
    allocation_bytes: u64,
    dedicated: bool,
}

impl VulkanOpaqueStorage {
    pub const fn allocation_bytes(&self) -> u64 {
        self.allocation_bytes
    }

    pub const fn dedicated(&self) -> bool {
        self.dedicated
    }

    pub(crate) const fn buffer(&self) -> vk::Buffer {
        self.backing.buffer
    }

    pub(crate) const fn semaphore(&self) -> vk::Semaphore {
        self.backing.semaphore
    }

    pub(super) const fn logical_bytes(&self) -> u64 {
        self.logical_bytes
    }

    pub(super) fn device(&self) -> &wgpu::Device {
        &self.backing.allocator.device
    }

    /// Wait on the payload's original binary semaphore, then acquire the
    /// buffer for a shader on the renderer queue in the same submission.
    ///
    /// # Safety
    /// The allocation must have been released to the external queue family and
    /// its semaphore must have a single unconsumed signal authorizing acquire.
    /// `owner` must retain this allocation and any outstanding external access.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) unsafe fn submit_shader_acquire<T: Send + Sync + 'static>(
        &self,
        queue: &wgpu::Queue,
        owner: Arc<T>,
        shader_stage: vk::PipelineStageFlags,
        record_consumer: impl FnOnce() -> wgpu::CommandBuffer,
    ) -> Result<wgpu::SubmissionIndex, VulkanOpaqueStorageError> {
        // SAFETY: the caller proves that this exact binary signal authorizes the acquire.
        let acquire = unsafe { self.record_shader_acquire(queue, owner, shader_stage) }?;
        VulkanShaderAcquire::submit(queue, [acquire], record_consumer())
    }

    /// # Safety
    /// The external producer must have ended its access and returned the
    /// allocation's original semaphore. Only this receipt may consume it.
    pub(super) unsafe fn record_shader_acquire<T: Send + Sync + 'static>(
        &self,
        queue: &wgpu::Queue,
        owner: Arc<T>,
        shader_stage: vk::PipelineStageFlags,
    ) -> Result<VulkanShaderAcquire, VulkanOpaqueStorageError> {
        let raw = &self.backing.allocator.raw;
        // SAFETY: the guard keeps the actual render queue alive during inspection.
        let hal = unsafe { queue.as_hal::<wgpu::hal::api::Vulkan>() }
            .filter(|hal| hal.raw_device().handle() == raw.handle())
            .ok_or(VulkanOpaqueStorageError::AcquireQueue)?;
        drop(hal);
        // The allocator retains this exact logical device.
        let device = self.device();
        let family = self.backing.allocator.queue_family;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian.vulkan-external-acquire"),
        });
        // SAFETY: the encoder and buffer are from the same retained device.
        // The semaphore wait covers this acquire and its shader consumer.
        unsafe {
            encoder.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|hal| {
                let hal = hal.ok_or(VulkanOpaqueStorageError::AcquireQueue)?;
                let barrier = vk::BufferMemoryBarrier::default()
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                    .dst_queue_family_index(family)
                    .buffer(self.buffer())
                    .offset(0)
                    .size(vk::WHOLE_SIZE);
                raw.cmd_pipeline_barrier(
                    hal.raw_handle(),
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    shader_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[barrier],
                    &[],
                );
                Ok::<_, VulkanOpaqueStorageError>(())
            })
        }?;
        Ok(VulkanShaderAcquire {
            queue: queue.clone(),
            barrier: encoder.finish(),
            semaphore: self.semaphore(),
            owner,
        })
    }

    /// Issue a fresh owned memory handle and semaphore handle.
    ///
    /// # Safety
    /// The caller must keep this storage alive through every local and foreign
    /// GPU use and obey the external queue ownership protocol before using it.
    /// Exporting the handles does not transfer queue ownership.
    pub unsafe fn export_handles(
        &self,
    ) -> Result<(OwnedOpaqueHandle, OwnedOpaqueHandle), VulkanOpaqueStorageError> {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: both objects are live on the device of their export tables.
            let memory = unsafe {
                self.backing.allocator.memory_export.get_memory_fd(
                    &vk::MemoryGetFdInfoKHR::default()
                        .memory(self.backing.memory)
                        .handle_type(OPAQUE.1),
                )
            }
            .map_err(native("export memory FD"))?;
            // SAFETY: a successful OPAQUE_FD export transfers ownership of the FD.
            let memory = unsafe { OwnedOpaqueHandle::from_raw_fd(memory) };
            let semaphore = unsafe {
                self.backing.allocator.semaphore_export.get_semaphore_fd(
                    &vk::SemaphoreGetFdInfoKHR::default()
                        .semaphore(self.backing.semaphore)
                        .handle_type(OPAQUE.2),
                )
            }
            .map_err(native("export semaphore FD"))?;
            Ok((memory, unsafe { OwnedOpaqueHandle::from_raw_fd(semaphore) }))
        }
        #[cfg(target_os = "windows")]
        {
            // SAFETY: both objects are live on the device of their export tables.
            let memory = unsafe {
                self.backing.allocator.memory_export.get_memory_win32_handle(
                    &vk::MemoryGetWin32HandleInfoKHR::default()
                        .memory(self.backing.memory)
                        .handle_type(OPAQUE.1),
                )
            }
            .map_err(native("export memory NT handle"))?;
            // SAFETY: a successful OPAQUE_WIN32 export returns a new owning NT handle.
            let memory = unsafe { OwnedOpaqueHandle::from_raw_handle(memory as _) };
            let semaphore = unsafe {
                self.backing.allocator.semaphore_export.get_semaphore_win32_handle(
                    &vk::SemaphoreGetWin32HandleInfoKHR::default()
                        .semaphore(self.backing.semaphore)
                        .handle_type(OPAQUE.2),
                )
            }
            .map_err(native("export semaphore NT handle"))?;
            Ok((memory, unsafe {
                OwnedOpaqueHandle::from_raw_handle(semaphore as _)
            }))
        }
    }
}

/// A recorded acquire that has not registered its external wait with wgpu.
/// Dropping this receipt before submission leaves the queue untouched.
pub(crate) struct VulkanShaderAcquire {
    queue: wgpu::Queue,
    barrier: wgpu::CommandBuffer,
    semaphore: vk::Semaphore,
    owner: Arc<dyn Send + Sync>,
}

impl VulkanShaderAcquire {
    pub(crate) fn matches_queue(&self, queue: &wgpu::Queue) -> bool {
        self.queue == *queue
    }

    pub(crate) fn submit(
        queue: &wgpu::Queue,
        acquires: impl IntoIterator<Item = Self>,
        consumer: wgpu::CommandBuffer,
    ) -> Result<wgpu::SubmissionIndex, VulkanOpaqueStorageError> {
        let acquires = acquires.into_iter().collect::<Vec<_>>();
        if acquires.is_empty() {
            return Ok(queue.submit([consumer]));
        }
        if acquires.iter().any(|acquire| !acquire.matches_queue(queue)) {
            return Err(VulkanOpaqueStorageError::AcquireQueue);
        }
        // Allocate before arming any waits. The guard keeps the queue alive.
        let mut barriers = Vec::with_capacity(acquires.len());
        let mut waits = Vec::with_capacity(acquires.len());
        let hal = unsafe { queue.as_hal::<wgpu::hal::api::Vulkan>() }
            .ok_or(VulkanOpaqueStorageError::AcquireQueue)?;
        for acquire in acquires {
            barriers.push(acquire.barrier);
            waits.push(PendingAcquireWait {
                queue,
                semaphore: acquire.semaphore,
                owner: acquire.owner,
            });
            hal.add_wait_semaphore(acquire.semaphore, None, vk::PipelineStageFlags::TOP_OF_PIPE);
        }
        drop(hal);
        let submission = queue.submit(barriers.into_iter().chain(std::iter::once(consumer)));
        drop(waits);
        Ok(submission)
    }
}

struct PendingAcquireWait<'a> {
    queue: &'a wgpu::Queue,
    semaphore: vk::Semaphore,
    owner: Arc<dyn Send + Sync>,
}

impl Drop for PendingAcquireWait<'_> {
    fn drop(&mut self) {
        // SAFETY: the guard still owns the semaphore's native allocation.
        let removed = unsafe { self.queue.as_hal::<wgpu::hal::api::Vulkan>() }
            .is_some_and(|hal| hal.remove_wait_semaphore(self.semaphore));
        if !removed {
            // On this queue, an earlier submit that consumed the wait also
            // orders later submissions. Keep the payload until queue completion.
            let owner = Arc::clone(&self.owner);
            self.queue.on_submitted_work_done(move || drop(owner));
        }
    }
}

struct Backing {
    allocator: Arc<VulkanOpaqueStorageAllocator>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    semaphore: vk::Semaphore,
}

impl Drop for Backing {
    fn drop(&mut self) {
        let raw = &self.allocator.raw;
        // SAFETY: locally owned Vulkan objects. Export callers must settle
        // their uses before dropping the storage. Vulkan accepts null handles.
        unsafe {
            raw.destroy_semaphore(self.semaphore, None);
            raw.destroy_buffer(self.buffer, None);
            raw.free_memory(self.memory, None);
        }
    }
}
