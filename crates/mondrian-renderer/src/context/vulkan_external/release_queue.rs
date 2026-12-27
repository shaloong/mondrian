//! The render device's separately reserved Vulkan queue owns external releases.

use super::storage::{
    native, OwnedOpaqueHandle, VulkanOpaqueStorage, VulkanOpaqueStorageAllocator,
    VulkanOpaqueStorageError, VulkanOpaqueStoragePlan, VulkanShaderAcquire,
};
use ash::vk;
use std::{
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::Instant,
};

/// One external release at a time. A failed or timed-out fence retains the
/// original allocation until retirement can be proved.
pub struct VulkanStorageReleaseQueue {
    allocator: Arc<VulkanOpaqueStorageAllocator>,
    queue: vk::Queue,
    family: u32,
    pending: Mutex<Option<ReleaseSubmission>>,
}

impl VulkanStorageReleaseQueue {
    /// # Safety
    /// The exact logical device must have created queue index 1 of `family`
    /// with zero flags. This owner must be the sole submitter on that queue.
    pub(in crate::context) unsafe fn new(
        device: &wgpu::Device,
        family: u32,
    ) -> Result<Self, VulkanOpaqueStorageError> {
        let allocator = VulkanOpaqueStorageAllocator::new(device)?;
        // SAFETY: the caller proves this queue was created and is reserved here.
        let queue = unsafe { allocator.raw().get_device_queue(family, 1) };
        Ok(Self {
            allocator,
            queue,
            family,
            pending: Mutex::new(None),
        })
    }

    pub fn allocator(&self) -> &Arc<VulkanOpaqueStorageAllocator> {
        &self.allocator
    }

    /// Claim the unique release slot without queueing or blocking. A timed-out
    /// submission can be reclaimed only after its original fence settles.
    pub fn try_reserve(
        &self,
    ) -> Result<Option<VulkanStorageReleaseReservation<'_>>, VulkanOpaqueStorageError> {
        let mut pending = match self.pending.try_lock() {
            Ok(pending) => pending,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => {
                return Err(VulkanOpaqueStorageError::ReleasePoisoned)
            }
        };
        if let Some(previous) = pending.as_mut() {
            if !previous.completed()? {
                return Ok(None);
            }
            drop(previous.storage.take());
        }
        Ok(Some(VulkanStorageReleaseReservation {
            queue: self,
            pending,
        }))
    }
}

/// Exclusive access from native output admission through submission. Dropping
/// an unused reservation returns the slot without scheduling GPU work.
pub struct VulkanStorageReleaseReservation<'a> {
    queue: &'a VulkanStorageReleaseQueue,
    pending: MutexGuard<'a, Option<ReleaseSubmission>>,
}

impl VulkanStorageReleaseReservation<'_> {
    /// The fence proves this release before a grant can be sent. An uncertain
    /// submission and all its resources remain with the queue.
    pub fn release(
        self,
        plan: VulkanOpaqueStoragePlan,
        max_physical_bytes: u64,
        deadline: Instant,
    ) -> Result<VulkanReleasedStorage, VulkanOpaqueStorageError> {
        let Self { queue, mut pending } = self;
        if !plan.belongs_to(&queue.allocator) {
            return Err(VulkanOpaqueStorageError::ReleaseDevice);
        }
        if Instant::now() >= deadline {
            return Err(VulkanOpaqueStorageError::ReleaseDeadline);
        }
        let storage = plan.allocate(max_physical_bytes)?;
        if pending.is_none() {
            *pending = Some(ReleaseSubmission::new(
                Arc::clone(&queue.allocator),
                queue.family,
            )?);
        }
        let submission = pending.as_mut().expect("initialized release slot");
        submission.record(queue.family, &storage)?;
        if Instant::now() >= deadline {
            return Err(VulkanOpaqueStorageError::ReleaseDeadline);
        }
        let commands = [submission.command];
        let signals = [storage.semaphore()];
        let submit =
            vk::SubmitInfo::default().command_buffers(&commands).signal_semaphores(&signals);
        // The slot retains the original allocation whenever the submission
        // outcome is uncertain.
        submission.storage = Some(storage);
        let raw = queue.allocator.raw();
        // SAFETY: the lock serializes the private queue. The slot owns the command
        // pool, storage, signal semaphore and unsignaled fence through completion.
        let submitted = unsafe { raw.queue_submit(queue.queue, &[submit], submission.fence) };
        submission.state = ReleaseState::after_submit(submitted);
        if let Err(status) = submitted {
            if submission.state != ReleaseState::Pending {
                drop(submission.storage.take());
            }
            return Err(native("submit external storage release")(status));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let nanos = remaining.as_nanos().min(u64::MAX as u128) as u64;
        // SAFETY: the submission owns this fence and holds the slot exclusively.
        let waited = unsafe { raw.wait_for_fences(&[submission.fence], true, nanos) };
        submission.observe_fence(waited.map(|()| true));
        match waited {
            Ok(()) => {
                let storage = submission.storage.take().expect("submitted storage");
                if Instant::now() >= deadline {
                    return Err(VulkanOpaqueStorageError::ReleaseDeadline);
                }
                Ok(VulkanReleasedStorage(storage))
            }
            Err(vk::Result::TIMEOUT) => Err(VulkanOpaqueStorageError::ReleaseDeadline),
            Err(status) => Err(native("wait for external storage release")(status)),
        }
    }
}

/// Local Vulkan use has finished and the exported binary semaphore was signaled.
pub struct VulkanReleasedStorage(VulkanOpaqueStorage);

impl std::fmt::Debug for VulkanReleasedStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VulkanReleasedStorage")
            .field("allocation_bytes", &self.allocation_bytes())
            .field("dedicated", &self.dedicated())
            .finish_non_exhaustive()
    }
}

impl VulkanReleasedStorage {
    pub(crate) fn device(&self) -> &wgpu::Device {
        self.0.device()
    }

    pub(crate) const fn logical_bytes(&self) -> u64 {
        self.0.logical_bytes()
    }

    pub const fn allocation_bytes(&self) -> u64 {
        self.0.allocation_bytes()
    }

    pub const fn dedicated(&self) -> bool {
        self.0.dedicated()
    }

    /// Submit a shader consumer on wgpu's queue after the external producer
    /// has returned this exact tightly packed buffer.
    ///
    /// # Safety
    /// The caller must have confirmed that the external scope initialized the
    /// entire buffer, ended every access and signaled its original semaphore.
    /// The recorder may bind the buffer for compute shader reads. It must only
    /// record work and keep all uses in the command returned for this submit.
    pub unsafe fn submit_returned(
        self,
        queue: &wgpu::Queue,
        record_consumer: impl FnOnce(&wgpu::Buffer) -> wgpu::CommandBuffer,
    ) -> Result<wgpu::SubmissionIndex, VulkanOpaqueStorageError> {
        // SAFETY: the returned allocation and all shader reads belong to this submission.
        let (acquire, command) = unsafe { self.record_returned(queue, record_consumer) }?;
        VulkanShaderAcquire::submit(queue, [acquire], command)
    }

    /// # Safety
    /// The producer must have returned this initialized allocation. The
    /// recorder may only bind the buffer for compute reads in the one command
    /// buffer later submitted with the returned acquire receipt.
    pub(crate) unsafe fn record_returned<R>(
        self,
        queue: &wgpu::Queue,
        record_consumer: impl FnOnce(&wgpu::Buffer) -> R,
    ) -> Result<(VulkanShaderAcquire, R), VulkanOpaqueStorageError> {
        let storage = Arc::new(self.0);
        // SAFETY: the receipt retains the external allocation until the queue
        // consumes the wait and retires. The command also retains its buffer.
        let acquire = unsafe {
            storage.record_shader_acquire(
                queue,
                Arc::clone(&storage),
                vk::PipelineStageFlags::COMPUTE_SHADER,
            )
        }?;
        let retained = Arc::clone(&storage);
        // SAFETY: the raw buffer belongs to this exact wgpu device and is
        // initialized by the settled external producer. The command will
        // acquire ownership before the first read.
        let buffer = unsafe {
            let raw = wgpu::hal::vulkan::Buffer::from_raw_externally_owned(
                storage.buffer(),
                Box::new(move || drop(retained)),
            );
            storage.device().create_buffer_from_hal::<wgpu::hal::api::Vulkan>(
                raw,
                &wgpu::BufferDescriptor {
                    label: Some("mondrian.vulkan-external-output"),
                    size: storage.logical_bytes(),
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                },
            )
        };
        Ok((acquire, record_consumer(&buffer)))
    }

    /// # Safety
    /// Keep this allocation alive until every external use is settled. The
    /// receiver must wait on the semaphore before using the released storage.
    pub unsafe fn export_handles(
        &self,
    ) -> Result<(OwnedOpaqueHandle, OwnedOpaqueHandle), VulkanOpaqueStorageError> {
        // SAFETY: the receipt has proven the release and the caller owns external settlement.
        unsafe { self.0.export_handles() }
    }
}

struct ReleaseSubmission {
    allocator: Arc<VulkanOpaqueStorageAllocator>,
    storage: Option<VulkanOpaqueStorage>,
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    state: ReleaseState,
}

/// A lost Vulkan device permits destruction of its submitted child objects.
/// The lost slot must never issue a release receipt or be used again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseState {
    Idle,
    Pending,
    DeviceLost,
}

impl ReleaseState {
    fn after_submit(result: Result<(), vk::Result>) -> Self {
        match result {
            // Vulkan guarantees that an allocation failure leaves the command
            // and its synchronization state unchanged.
            Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY) => {
                Self::Idle
            }
            Err(vk::Result::ERROR_DEVICE_LOST) => Self::DeviceLost,
            _ => Self::Pending,
        }
    }

    fn observe_fence(&mut self, result: Result<bool, vk::Result>) {
        match result {
            Ok(true) => *self = Self::Idle,
            Err(vk::Result::ERROR_DEVICE_LOST) => *self = Self::DeviceLost,
            _ => {}
        }
    }
}

impl ReleaseSubmission {
    fn new(
        allocator: Arc<VulkanOpaqueStorageAllocator>,
        family: u32,
    ) -> Result<Self, VulkanOpaqueStorageError> {
        let mut slot = Self {
            allocator,
            storage: None,
            pool: vk::CommandPool::null(),
            command: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            state: ReleaseState::Idle,
        };
        let raw = slot.allocator.raw();
        // SAFETY: the reserved queue's family and device were verified at creation.
        slot.pool = unsafe {
            raw.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT)
                    .queue_family_index(family),
                None,
            )
        }
        .map_err(native("create external release command pool"))?;
        // SAFETY: the fresh pool is exclusive to this slot.
        slot.command = unsafe {
            raw.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(slot.pool)
                    .command_buffer_count(1),
            )
        }
        .map_err(native("allocate external release command"))?[0];
        // SAFETY: create one unsignaled fence on the same live device.
        slot.fence = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(native("create external release fence"))?;
        Ok(slot)
    }

    fn record(
        &mut self,
        family: u32,
        storage: &VulkanOpaqueStorage,
    ) -> Result<(), VulkanOpaqueStorageError> {
        let raw = self.allocator.raw();
        // SAFETY: admission proved the previous command retired from this slot.
        // The fresh allocation is private and has no writes to make available.
        unsafe {
            raw.reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())
                .map_err(native("reset external release command pool"))?;
            raw.reset_fences(&[self.fence])
                .map_err(native("reset external release fence"))?;
            raw.begin_command_buffer(
                self.command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(native("begin external release command"))?;
            let release = vk::BufferMemoryBarrier::default()
                .src_queue_family_index(family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .buffer(storage.buffer())
                .offset(0)
                .size(vk::WHOLE_SIZE);
            raw.cmd_pipeline_barrier(
                self.command,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[release],
                &[],
            );
            raw.end_command_buffer(self.command)
                .map_err(native("end external release command"))
        }
    }

    fn observe_fence(&mut self, result: Result<bool, vk::Result>) {
        self.state.observe_fence(result);
        if self.state == ReleaseState::DeviceLost {
            // This submission never issued its storage to a foreign queue.
            drop(self.storage.take());
        }
    }

    fn completed(&mut self) -> Result<bool, VulkanOpaqueStorageError> {
        match self.state {
            ReleaseState::Idle => Ok(true),
            ReleaseState::DeviceLost => Err(native("poll external storage release")(
                vk::Result::ERROR_DEVICE_LOST,
            )),
            ReleaseState::Pending => {
                // SAFETY: the submission retains the fence and its original device.
                let result = unsafe { self.allocator.raw().get_fence_status(self.fence) };
                self.observe_fence(result);
                result.map_err(native("poll external storage release"))
            }
        }
    }
}

impl Drop for ReleaseSubmission {
    fn drop(&mut self) {
        let _ = self.completed();
        if self.state == ReleaseState::Pending {
            // Keep the device, buffer, command pool and fence alive together.
            // This path occurs only on owner teardown with unproven completion.
            std::mem::forget(self.storage.take());
            tracing::error!("unsettled Vulkan storage release retained on queue teardown");
            return;
        }
        let raw = self.allocator.raw();
        // SAFETY: allocation failure left no submission, its fence retired it,
        // or Vulkan reported device loss and permits child object destruction.
        unsafe {
            raw.destroy_fence(self.fence, None);
            raw.destroy_command_pool(self.pool, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[ignore = "requires a physical Vulkan adapter with an extra queue and opaque storage"]
    fn renderer_recovers_external_queue_ownership_on_wgpu() {
        let gpu = pollster::block_on(crate::GpuContext::new()).unwrap();
        let release = gpu.vulkan_storage_release().expect("reserved Vulkan release queue");
        let plan = release.allocator().plan(4096).unwrap();
        let bytes = plan.required_bytes();
        let window = Duration::from_secs(4);
        let storage = Arc::new(
            release
                .try_reserve()
                .unwrap()
                .expect("free release slot")
                .release(plan, bytes, Instant::now() + window)
                .unwrap()
                .0,
        );
        let empty_command = || {
            gpu.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
                .finish()
        };

        // SAFETY: the release signaled the semaphore and handed storage to
        // EXTERNAL. No handles left this test and no foreign queue touched it.
        let canceled = unsafe {
            storage.record_shader_acquire(
                &gpu.queue,
                Arc::clone(&storage),
                vk::PipelineStageFlags::COMPUTE_SHADER,
            )
        }
        .unwrap();
        // An unrelated Viewer submit may run while the unpublished candidate
        // is being retired. It must not steal that candidate's binary wait.
        let unrelated = gpu.queue.submit([empty_command()]);
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(unrelated),
                timeout: Some(window),
            })
            .expect("unrelated queue work completes with an acquire still recorded");
        drop(canceled);
        assert_eq!(
            Arc::strong_count(&storage),
            1,
            "cancellation releases the acquire owner"
        );

        // SAFETY: the canceled receipt never consumed the original signal. The
        // replacement consumes it directly without reading the storage.
        let submission = unsafe {
            storage.submit_shader_acquire(
                &gpu.queue,
                Arc::clone(&storage),
                vk::PipelineStageFlags::COMPUTE_SHADER,
                empty_command,
            )
        }
        .unwrap();
        drop(storage);
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(window),
            })
            .expect("wgpu acquired the released buffer and retired its allocation");
    }

    #[test]
    fn release_state_distinguishes_device_loss_from_unproven_completion() {
        let mut state = ReleaseState::after_submit(Ok(()));
        for result in [
            Ok(false),
            Err(vk::Result::TIMEOUT),
            Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY),
        ] {
            state.observe_fence(result);
            assert_eq!(state, ReleaseState::Pending);
        }
        state.observe_fence(Err(vk::Result::ERROR_DEVICE_LOST));
        assert_eq!(state, ReleaseState::DeviceLost);
        assert_eq!(
            ReleaseState::after_submit(Err(vk::Result::ERROR_DEVICE_LOST)),
            ReleaseState::DeviceLost
        );
        assert_eq!(
            ReleaseState::after_submit(Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)),
            ReleaseState::Idle
        );
        state = ReleaseState::after_submit(Ok(()));
        state.observe_fence(Ok(true));
        assert_eq!(state, ReleaseState::Idle);
    }

    #[test]
    #[ignore = "requires a physical Vulkan adapter with an extra queue and opaque storage"]
    fn renderer_vulkan_releases_and_signals_on_its_private_queue() {
        let gpu = pollster::block_on(crate::GpuContext::new()).unwrap();
        let release = gpu.vulkan_storage_release().expect("device with a reserved Vulkan queue");

        // SAFETY: only compare the queues while borrowing the live logical device.
        let hal = unsafe { gpu.device.as_hal::<wgpu::hal::api::Vulkan>() }.unwrap();
        assert_ne!(hal.raw_queue(), release.queue);
        assert_eq!(hal.queue_family_index(), release.family);
        drop(hal);

        let plan = release.allocator().plan(4096).unwrap();
        let bytes = plan.required_bytes();
        assert!(matches!(
            release.try_reserve().unwrap().expect("free release slot").release(
                plan,
                bytes,
                Instant::now()
            ),
            Err(VulkanOpaqueStorageError::ReleaseDeadline),
        ));
        assert!(release.pending.lock().unwrap().is_none());

        // Interleave work on wgpu's queue without handing it the external signal.
        let render = gpu.queue.submit([]);
        let plan = release.allocator().plan(4096).unwrap();
        let bytes = plan.required_bytes();
        let window = Duration::from_secs(4);
        let ready = release
            .try_reserve()
            .unwrap()
            .expect("free release slot")
            .release(plan, bytes, Instant::now() + window)
            .expect("exact submission fence completed");
        let release_slot = || {
            let pending = release.pending.lock().unwrap();
            let slot = pending.as_ref().expect("created release slot");
            assert_eq!(slot.state, ReleaseState::Idle);
            assert!(slot.storage.is_none());
            (slot.pool, slot.command, slot.fence)
        };
        let first_slot = release_slot();
        let plan = release.allocator().plan(4096).unwrap();
        let bytes = plan.required_bytes();
        let second = release
            .try_reserve()
            .unwrap()
            .expect("free release slot")
            .release(plan, bytes, Instant::now() + window)
            .expect("second allocation releases through the same slot");
        assert_eq!(release_slot(), first_slot);
        drop(second);
        // SAFETY: no external consumer is given the handles in this test.
        drop(unsafe { ready.export_handles() }.unwrap());

        let raw = release.allocator.raw();
        let wait = [ready.0.semaphore()];
        let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
        let submit = vk::SubmitInfo::default().wait_semaphores(&wait).wait_dst_stage_mask(&stages);
        let lock = release.pending.lock().unwrap();
        // SAFETY: the queue lock is held, and the released storage owns the
        // signaled semaphore. The empty submit only consumes that signal.
        let fence = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) }.unwrap();
        let completed = unsafe {
            raw.queue_submit(release.queue, &[submit], fence)
                .and_then(|()| raw.wait_for_fences(&[fence], true, window.as_nanos() as u64))
        };
        if let Err(status) = completed {
            // A failed witness has no proof that the semaphore retired.
            std::mem::forget(ready);
            panic!("private release signal was not consumed: {status:?}");
        }
        // SAFETY: the consuming submission's fence completed.
        unsafe { raw.destroy_fence(fence, None) };
        drop(lock);

        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(render),
                timeout: Some(window),
            })
            .expect("independent wgpu submission completed");
    }
}
