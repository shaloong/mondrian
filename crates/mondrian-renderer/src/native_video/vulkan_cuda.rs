//! CUDA -> Vulkan storage-buffer bridge. One GPU pixel copy, no CPU pixels.
use super::cuda_driver::{self as cu, CudaDriver};
use super::direct_backend::{DirectNativeBufferSynchronization, DirectNativeYuvBuffer};
use super::native_release::{DeferredNativeOwner, NativeReleaseOwner, ReleaseError};
use crate::context::{VulkanOpaqueStorage, VulkanOpaqueStorageAllocator};
use crate::{
    GpuNativeDecodedFrameImportError, GpuNativeDecodedFrameImportSupport,
    GpuNativeDecodedFrameTextureFormat,
};
use ash::vk;
use mondrian_media::{
    DecodedGpuFrameHandleKind, FfmpegNativeDecodedFrameResource, PreviewNativeDecodedFrame,
    PreviewNativeDecodedFrameHandle,
};
use std::ffi::c_void;
use std::os::fd::IntoRawFd;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::Instant;

fn rejected(reason: impl ToString) -> GpuNativeDecodedFrameImportError {
    GpuNativeDecodedFrameImportError::BackendRejected { reason: reason.to_string() }
}

// This is a declared allocation policy, not an assumed driver requirement.
// vkGetBufferMemoryRequirements must fit it before any memory is allocated.
pub(crate) fn cuda_buffer_layout(
    width: u32,
    height: u32,
    component_bytes: u32,
) -> Option<(u32, u32, u64)> {
    if width == 0 || height == 0 || !matches!(component_bytes, 1 | 2) {
        return None;
    }
    let row = width.div_ceil(2).checked_mul(2)?.checked_mul(component_bytes)?;
    let row = row.checked_add(255)? & !255;
    let offset = row.checked_mul(height)?;
    let bytes = u64::from(offset).checked_add(u64::from(row) * u64::from(height.div_ceil(2)))?;
    let capacity = bytes.checked_add(65535)? & !65535;
    if capacity > u64::from(u32::MAX) {
        return None;
    }
    Some((row, offset, capacity))
}

#[derive(Default)]
struct CudaTransferLifecycle {
    retained: AtomicUsize,
    cleanup_failed: AtomicBool,
}
impl CudaTransferLifecycle {
    fn admit(&self) -> Result<(), GpuNativeDecodedFrameImportError> {
        if self.cleanup_failed.load(Ordering::Acquire) {
            return Err(rejected(
                "CUDA native import stopped after an unclosed cleanup failure",
            ));
        }
        self.retained
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                count.checked_add(1)
            })
            .map(|_| ())
            .map_err(|_| rejected("CUDA transfer owner counter exhausted"))
    }

    fn complete(&self, failed: bool) {
        if failed {
            self.cleanup_failed.store(true, Ordering::Release);
        } else {
            self.retained.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

pub(super) struct CudaPlaneAdapter {
    pub support: GpuNativeDecodedFrameImportSupport,
    driver: Arc<CudaDriver>,
    storage: Arc<VulkanOpaqueStorageAllocator>,
    uuid: [u8; 16],
    lifecycle: Arc<CudaTransferLifecycle>,
    release: NativeReleaseOwner,
}
impl CudaPlaneAdapter {
    pub fn new(device: &wgpu::Device) -> Result<Self, GpuNativeDecodedFrameImportError> {
        let storage = VulkanOpaqueStorageAllocator::new(device).map_err(rejected)?;
        let capability = storage.capability();
        let driver = CudaDriver::load().map_err(rejected)?;
        let ordinal =
            u16::try_from(driver.matching_ordinal(capability.device_uuid).map_err(rejected)?)
                .map_err(|_| rejected("CUDA ordinal exceeds the device-selector contract"))?;
        Ok(Self {
            support: GpuNativeDecodedFrameImportSupport::ready_gpu_bridge_copy(
                vec![DecodedGpuFrameHandleKind::CudaDeviceMemory],
                vec![
                    GpuNativeDecodedFrameTextureFormat::Nv12,
                    GpuNativeDecodedFrameTextureFormat::P010,
                ],
            )
            .with_renderer_backend_label("wgpu Vulkan CUDA buffer bridge + shared YUV/OCIO")
            .with_hardware_decode_device_selector(
                mondrian_media::HwAccelDeviceSelector::CudaDeviceOrdinal(ordinal),
            ),
            storage,
            driver,
            uuid: capability.device_uuid,
            lifecycle: Arc::new(CudaTransferLifecycle::default()),
            release: NativeReleaseOwner::new().map_err(rejected)?,
        })
    }
    pub fn poll_retirement(&mut self) -> Result<bool, GpuNativeDecodedFrameImportError> {
        self.release.poll_retirement().map_err(rejected)
    }

    pub fn retained_owners(&self) -> usize {
        self.lifecycle
            .retained
            .load(Ordering::Acquire)
            .max(self.release.retained_owners())
    }

    /// Wait for the release worker to consume already released transfers while
    /// leaving this adapter open for later frame admission.
    pub fn wait_for_released_owners_until(
        &self,
        deadline: Instant,
    ) -> Result<(), GpuNativeDecodedFrameImportError> {
        self.release.wait_for_idle_until(deadline).map_err(|error| match error {
            super::native_release::ReleaseError::DeadlineExceeded { remaining } => {
                GpuNativeDecodedFrameImportError::NativeReleaseDeadlineExceeded { remaining }
            }
            error => rejected(error),
        })
    }

    pub fn import(
        &self,
        device: &wgpu::Device,
        native: &PreviewNativeDecodedFrame,
    ) -> Result<DirectNativeYuvBuffer, GpuNativeDecodedFrameImportError> {
        let resource = native
            .handle
            .resource::<FfmpegNativeDecodedFrameResource>()
            .ok_or_else(|| rejected("CUDA frame lacks retained FFmpeg ownership"))?;
        let view = resource.cuda_frame().map_err(rejected)?;
        if (view.width, view.height, view.format)
            != (native.width, native.height, native.surface_format)
        {
            return Err(rejected(
                "CUDA physical surface differs from the admitted native frame",
            ));
        }
        let component = if view.format == mondrian_media::DecodedVideoSurfaceFormat::P010 {
            2
        } else {
            1
        };
        let (row, offset, capacity) = cuda_buffer_layout(view.width, view.height, component)
            .ok_or_else(|| rejected("CUDA buffer extent overflow"))?;
        if !self.storage.is_device(device) {
            return Err(rejected(
                "CUDA bridge belongs to a different logical Vulkan device",
            ));
        }
        let release = self.release.admit().map_err(|error| match error {
            ReleaseError::Pending => {
                GpuNativeDecodedFrameImportError::Backpressure { reason: error.to_string() }
            }
            _ => rejected(error),
        })?;
        self.lifecycle.admit()?;
        let mut owner = release.retain(TransferAllocation {
            storage: None,
            driver: Arc::clone(&self.driver),
            context: view.context,
            stream: std::ptr::null_mut(),
            event: std::ptr::null_mut(),
            cuda_memory: std::ptr::null_mut(),
            cuda_semaphore: std::ptr::null_mut(),
            mapped: 0,
            source: Some(native.handle.clone()),
            lifecycle: Arc::clone(&self.lifecycle),
        });
        let guard = unsafe { self.driver.enter(view.context) }.map_err(rejected)?;
        self.driver.require_current_uuid(self.uuid).map_err(rejected)?;
        owner.storage = Some(
            self.storage
                .plan(capacity)
                .map_err(rejected)?
                .allocate(capacity)
                .map_err(rejected)?,
        );
        let allocation_bytes = owner.storage().allocation_bytes();
        let dedicated = owner.storage().dedicated();
        // SAFETY: the exact-device TransferAllocation owns the storage through both Vulkan and CUDA use.
        let (fd, semaphore_fd) = unsafe { owner.storage().export_handles() }.map_err(rejected)?;
        let descriptor = cu::MemoryHandle {
            kind: 1,
            handle: cu::ExternalHandle { fd: std::os::fd::AsRawFd::as_raw_fd(&fd) },
            size: allocation_bytes,
            flags: u32::from(dedicated),
            reserved: [0; 16],
        };
        cu::acquire(
            "cuImportExternalMemory",
            &mut owner.cuda_memory,
            |output| unsafe { (self.driver.import_memory)(output, &descriptor) },
        )
        .map_err(rejected)?;
        let _transferred_fd = fd.into_raw_fd(); // CUDA consumes the fd on success only.
        let cuda_memory = owner.cuda_memory;
        cu::acquire(
            "cuExternalMemoryGetMappedBuffer",
            &mut owner.mapped,
            |output| unsafe {
                (self.driver.map_buffer)(
                    output,
                    cuda_memory,
                    &cu::BufferDesc {
                        offset: 0,
                        size: capacity,
                        flags: 0,
                        reserved: [0; 16],
                    },
                )
            },
        )
        .map_err(rejected)?;
        let descriptor = cu::SemaphoreHandle {
            kind: 1,
            handle: cu::ExternalHandle { fd: std::os::fd::AsRawFd::as_raw_fd(&semaphore_fd) },
            flags: 0,
            reserved: [0; 16],
        };
        cu::acquire(
            "cuImportExternalSemaphore",
            &mut owner.cuda_semaphore,
            |output| unsafe { (self.driver.import_semaphore)(output, &descriptor) },
        )
        .map_err(rejected)?;
        let _transferred_fd = semaphore_fd.into_raw_fd();
        cu::acquire("cuStreamCreate", &mut owner.stream, |output| unsafe {
            (self.driver.stream_create)(output, 1)
        })
        .map_err(rejected)?;
        cu::acquire("cuEventCreate", &mut owner.event, |output| unsafe {
            (self.driver.event_create)(output, 2)
        })
        .map_err(rejected)?;
        cu::check("cuEventRecord", unsafe {
            (self.driver.event_record)(owner.event, view.stream)
        })
        .map_err(rejected)?;
        cu::check("cuStreamWaitEvent", unsafe {
            (self.driver.stream_wait_event)(owner.stream, owner.event, 0)
        })
        .map_err(rejected)?;
        // Initialize allocation padding as required by wgpu's imported-buffer contract.
        cu::check("cuMemsetD8Async", unsafe {
            (self.driver.memset)(owner.mapped, 0, capacity as usize, owner.stream)
        })
        .map_err(rejected)?;
        for plane in 0..2 {
            let columns = if plane == 0 {
                view.width
            } else {
                view.width.div_ceil(2) * 2
            };
            let copy = cu::Copy2d {
                src_x: 0,
                src_y: 0,
                src_kind: 2,
                src_host: std::ptr::null(),
                src_device: view.planes[plane].0,
                src_array: std::ptr::null_mut(),
                src_pitch: view.planes[plane].1,
                dst_x: 0,
                dst_y: 0,
                dst_kind: 2,
                dst_host: std::ptr::null_mut(),
                dst_device: owner.mapped + if plane == 0 { 0 } else { offset as usize },
                dst_array: std::ptr::null_mut(),
                dst_pitch: row as usize,
                width_bytes: columns as usize * component as usize,
                height: if plane == 0 {
                    view.height as usize
                } else {
                    view.height.div_ceil(2) as usize
                },
            };
            cu::check("cuMemcpy2DAsync", unsafe {
                (self.driver.copy_2d)(&copy, owner.stream)
            })
            .map_err(rejected)?;
        }
        cu::check("cuSignalExternalSemaphoresAsync", unsafe {
            (self.driver.signal)(
                &owner.cuda_semaphore,
                &cu::SignalParams::default(),
                1,
                owner.stream,
            )
        })
        .map_err(rejected)?;
        guard.finish().map_err(rejected)?;
        let owner = Arc::new(owner);
        let retained = Arc::clone(&owner);
        // SAFETY: exact active device, fully initialized storage after its staged
        // semaphore wait; the callback consumes native handles after last GPU use.
        let hal_buffer = unsafe {
            wgpu::hal::vulkan::Buffer::from_raw_externally_owned(
                owner.storage().buffer(),
                native_buffer_drop_callback(retained),
            )
        };
        let buffer = unsafe {
            device.create_buffer_from_hal::<wgpu::hal::api::Vulkan>(
                hal_buffer,
                &wgpu::BufferDescriptor {
                    label: Some("mondrian.cuda-native-yuv"),
                    size: capacity,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                },
            )
        };
        Ok(DirectNativeYuvBuffer {
            buffer,
            row_pitch: row,
            chroma_offset: offset,
            synchronization: Box::new(TransferSubmission { owner }),
        })
    }
}

type TransferOwner = DeferredNativeOwner<TransferAllocation>;

struct TransferAllocation {
    storage: Option<VulkanOpaqueStorage>,
    driver: Arc<CudaDriver>,
    context: *mut c_void,
    stream: *mut c_void,
    event: *mut c_void,
    cuda_memory: *mut c_void,
    cuda_semaphore: *mut c_void,
    mapped: usize,
    source: Option<PreviewNativeDecodedFrameHandle>,
    lifecycle: Arc<CudaTransferLifecycle>,
}
// SAFETY: publication occurs only after immutable initialization. The final
// owner enters its retained FFmpeg CUDA context on the dropping thread. Native
// work is stream-ordered and Vulkan use retains this owner through completion.
unsafe impl Send for TransferAllocation {}
unsafe impl Sync for TransferAllocation {}
impl TransferAllocation {
    fn storage(&self) -> &VulkanOpaqueStorage {
        self.storage.as_ref().expect("CUDA bridge retains its Vulkan allocation")
    }
}

impl Drop for TransferAllocation {
    fn drop(&mut self) {
        let mut failed = false;
        match unsafe { self.driver.enter(self.context) } {
            Ok(guard) => {
                if let Err(error) = run_cleanup_steps(|step| unsafe {
                    let (name, code) = match step {
                        0 if !self.stream.is_null() => {
                            ("stream synchronize", (self.driver.stream_sync)(self.stream))
                        }
                        1 if !self.cuda_semaphore.is_null() => (
                            "semaphore destroy",
                            (self.driver.destroy_semaphore)(self.cuda_semaphore),
                        ),
                        2 if self.mapped != 0 => {
                            ("mapped buffer free", (self.driver.free)(self.mapped))
                        }
                        3 if !self.cuda_memory.is_null() => (
                            "external memory destroy",
                            (self.driver.destroy_memory)(self.cuda_memory),
                        ),
                        4 if !self.event.is_null() => {
                            ("event destroy", (self.driver.event_destroy)(self.event))
                        }
                        5 if !self.stream.is_null() => {
                            ("stream destroy", (self.driver.stream_destroy)(self.stream))
                        }
                        _ => return Ok(()),
                    };
                    cu::check(name, code)
                }) {
                    failed = true;
                    tracing::error!(%error, "CUDA bridge cleanup failed");
                }
                if let Err(error) = guard.finish() {
                    failed = true;
                    tracing::error!(%error,"CUDA cleanup context restoration failed");
                }
            }
            Err(error) => {
                failed = true;
                tracing::error!(%error,"CUDA cleanup context unavailable");
            }
        }
        if failed {
            self.lifecycle.complete(true);
            // Foreign failure does not prove completion or destruction. Preserve
            // the remaining raw handles and their parent lifetimes; the sticky
            // owner count rejects a successful Renderer shutdown receipt. This
            // exceptional quarantine intentionally cannot be recycled or retried.
            std::mem::forget(self.storage.take());
            std::mem::forget(Arc::clone(&self.driver));
            std::mem::forget(self.source.clone());
            return;
        }
        drop(self.storage.take());
        finish_successful_transfer(&self.lifecycle, &mut self.source);
    }
}

fn native_buffer_drop_callback<T: Send + Sync + 'static>(owner: T) -> wgpu::hal::DropCallback {
    Box::new(move || drop(owner))
}

fn finish_successful_transfer<T>(lifecycle: &CudaTransferLifecycle, source: &mut Option<T>) {
    // FFmpeg source destruction can itself enter the native driver. Keep this
    // transfer counted until that retained source has actually been consumed.
    drop(source.take());
    lifecycle.complete(false);
}
// Native resources form a dependency chain: later releases require earlier proof.
fn run_cleanup_steps(
    mut step: impl FnMut(u8) -> Result<(), cu::CudaError>,
) -> Result<(), cu::CudaError> {
    for index in 0..6 {
        step(index)?;
    }
    Ok(())
}

struct TransferSubmission {
    owner: Arc<TransferOwner>,
}

impl DirectNativeBufferSynchronization for TransferSubmission {
    fn submit(
        &self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        command: wgpu::CommandBuffer,
    ) -> Result<(), GpuNativeDecodedFrameImportError> {
        // SAFETY: this transfer enters the graph after CUDA has queued the
        // signal of this exact semaphore. Its owner retains the foreign
        // writes and allocation through the rendering submission.
        unsafe {
            self.owner.storage().submit_shader_acquire(
                queue,
                Arc::clone(&self.owner),
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                || command,
            )
        }
        .map(|_| ())
        .map_err(rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::cuda_buffer_layout;

    #[test]
    fn external_buffer_callback_does_not_execute_foreign_drop_inline() {
        use std::sync::{mpsc, Mutex};
        use std::time::Duration;

        struct NativeOwner {
            entered: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl Drop for NativeOwner {
            fn drop(&mut self) {
                self.entered.send(()).expect("destructor observation");
                self.release
                    .get_mut()
                    .expect("release receiver")
                    .recv_timeout(Duration::from_secs(5))
                    .expect("test always releases the foreign destructor");
            }
        }
        let (entered, entry) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (returned, completion) = mpsc::channel();
        let mut executor = super::NativeReleaseOwner::new().expect("release executor");
        let callback = super::native_buffer_drop_callback(
            executor
                .admit()
                .expect("admitted")
                .retain(NativeOwner { entered, release: Mutex::new(released) }),
        );
        let caller = std::thread::spawn(move || {
            callback();
            returned.send(()).expect("callback completion observation");
        });
        let entered = entry.recv_timeout(Duration::from_secs(2));
        let callback_returned = completion.recv_timeout(Duration::from_millis(100));
        // Consume the actual test owner before asserting, including on failure.
        assert!(matches!(
            executor.admit(),
            Err(super::ReleaseError::Pending)
        ));
        assert!(!executor.poll_retirement().expect("pending retirement"));
        release.send(()).expect("release native destruction");
        caller.join().expect("callback caller joined");
        entered.expect("native destruction started");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !executor.poll_retirement().expect("release worker joined") {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(
            callback_returned.is_ok(),
            "wgpu may hold its queue/resource locks while invoking this callback; foreign Drop must not run inline"
        );
    }

    #[test]
    fn source_destruction_precedes_zero_retained_transfer_receipt() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        struct Source {
            lifecycle: Arc<super::CudaTransferLifecycle>,
            observed: Arc<AtomicUsize>,
        }
        impl Drop for Source {
            fn drop(&mut self) {
                self.observed.store(
                    self.lifecycle.retained.load(Ordering::Acquire),
                    Ordering::Release,
                );
            }
        }
        let lifecycle = Arc::new(super::CudaTransferLifecycle::default());
        lifecycle.admit().expect("transfer admission");
        let observed = Arc::new(AtomicUsize::new(usize::MAX));
        let mut source = Some(Source {
            lifecycle: Arc::clone(&lifecycle),
            observed: Arc::clone(&observed),
        });
        super::finish_successful_transfer(&lifecycle, &mut source);
        // Mirrors the remaining field destruction after TransferOwner::drop.
        drop(source);
        assert_eq!(
            observed.load(Ordering::Acquire),
            1,
            "the source's native destructor must finish before the owner reports zero"
        );
        assert_eq!(lifecycle.retained.load(Ordering::Acquire), 0);
    }

    #[test]
    fn quarantined_cleanup_rejects_future_transfer_admission() {
        let lifecycle = super::CudaTransferLifecycle::default();
        lifecycle.admit().expect("initial transfer");
        let cleanup = super::run_cleanup_steps(|_| {
            Err(super::cu::CudaError::Call {
                operation: "injected stream completion failure",
                code: 999,
            })
        });
        lifecycle.complete(cleanup.is_err());
        assert!(
            lifecycle.admit().is_err(),
            "failed cleanup must stop later resource acquisition"
        );
        assert_eq!(
            lifecycle.retained.load(std::sync::atomic::Ordering::Acquire),
            1,
            "failed owner remains counted; rejected requests allocate no owner"
        );
    }

    #[test]
    fn cleanup_failure_cannot_release_dependent_native_resources() {
        for fail_at in 0..6 {
            let mut visited = Vec::new();
            let result = super::run_cleanup_steps(|step| {
                visited.push(step);
                if step == fail_at {
                    Err(super::cu::CudaError::Call { operation: "injected cleanup", code: 999 })
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err());
            assert_eq!(
                visited,
                (0..=fail_at).collect::<Vec<_>>(),
                "a failed native proof must stop dependent destruction"
            );
        }
    }

    #[test]
    fn transfer_storage_charges_both_planes_and_alignment() {
        assert_eq!(cuda_buffer_layout(5, 3, 1), Some((256, 768, 65536)));
        assert_eq!(
            cuda_buffer_layout(3840, 2160, 2),
            Some((7680, 16_588_800, 24_903_680))
        );
        for (width, height, bytes) in [
            (0, 1, 1),
            (1, 0, 1),
            (1, 1, 3),
            (u32::MAX, 1, 2),
            (1, u32::MAX, 1),
            (65536, 65536, 2),
        ] {
            assert_eq!(cuda_buffer_layout(width, height, bytes), None);
        }
    }
}
