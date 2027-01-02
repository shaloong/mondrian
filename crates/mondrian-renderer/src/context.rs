//! wgpu GPU 上下文初始化

use mondrian_core::Result;
use std::sync::Arc;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod vulkan_external;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) use vulkan_external::VulkanShaderAcquire;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use vulkan_external::{
    vulkan_opaque_buffer_export, VulkanOpaqueBufferExport, VulkanOpaqueBufferExportUnavailable,
    VulkanOpaqueHandleKind, VulkanOpaqueStorage, VulkanOpaqueStorageAllocator,
    VulkanOpaqueStorageError, VulkanOpaqueStoragePlan, VulkanReleasedStorage,
    VulkanStorageReleaseQueue, VulkanStorageReleaseReservation,
};

/// Effect parity runs on hardware by default. Hosted CI names its software
/// provider explicitly and must actually open that provider. Both paths run
/// the same draws, readbacks and accuracy checks. Hardware qualification and
/// timing probes keep their own admission checks and never call this helper.
#[cfg(test)]
pub(crate) fn assert_effect_test_adapter(info: &wgpu::AdapterInfo) {
    let provider = std::env::var_os("MONDRIAN_EFFECT_TEST_ADAPTER");
    let accepted = match provider.as_deref().map(std::ffi::OsStr::to_str) {
        None | Some(Some("hardware")) => matches!(
            info.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        ),
        Some(Some("llvmpipe")) => {
            info.backend == wgpu::Backend::Vulkan
                && info.device_type == wgpu::DeviceType::Cpu
                && info.name.starts_with("llvmpipe")
        }
        Some(Some("warp")) => {
            info.backend == wgpu::Backend::Dx12
                && info.device_type == wgpu::DeviceType::Cpu
                && info.vendor == 0x1414
        }
        _ => false,
    };
    assert!(
        accepted,
        "Unexpected effect test adapter for {provider:?}: {info:?}"
    );
}

struct OpenedRenderDevice {
    device: wgpu::Device,
    queue: wgpu::Queue,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    vulkan_release: Option<Arc<VulkanStorageReleaseQueue>>,
}

async fn request_render_device(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
) -> Result<OpenedRenderDevice> {
    #[cfg(target_os = "linux")]
    let mut constrained;
    #[cfg(target_os = "linux")]
    let descriptor = if matches!(descriptor.memory_hints, wgpu::MemoryHints::Performance)
        && crate::gpu_memory_capacity::prefers_small_vulkan_blocks(adapter)
    {
        constrained = descriptor.clone();
        constrained.memory_hints = wgpu::MemoryHints::MemoryUsage;
        &constrained
    } else {
        descriptor
    };
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    if adapter.get_info().backend == wgpu::Backend::Vulkan
        && !descriptor.required_features.intersects(wgpu::Features::all_experimental_mask())
        && adapter.features().contains(descriptor.required_features)
        && descriptor.required_limits.check_limits(&adapter.limits())
    {
        let opened = {
            // SAFETY: the HAL guard borrows this exact adapter.
            let hal = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() };
            hal.and_then(|hal| {
                let shared = hal.shared_instance();
                let physical = hal.raw_physical_device();
                // SAFETY: both handles come from this live adapter guard.
                if !unsafe { vulkan_external::supports_external_queries(shared, physical) } {
                    return None;
                }
                // SAFETY: the physical device belongs to this live instance.
                let extensions = match unsafe {
                    shared.raw_instance().enumerate_device_extension_properties(physical)
                } {
                    Ok(extensions) => extensions,
                    Err(error) => {
                        tracing::warn!(%error, "could not query optional Vulkan external extensions");
                        return None;
                    }
                };
                let extra = vulkan_external::OPAQUE_EXTENSIONS;
                if !extra.iter().all(|name| {
                    extensions.iter().any(|extension| {
                        // SAFETY: Vulkan guarantees a null-terminated extension name.
                        (unsafe { std::ffi::CStr::from_ptr(extension.extension_name.as_ptr()) })
                            == *name
                    })
                }) {
                    return None;
                }

                // SAFETY: the physical device belongs to this live instance.
                let families = unsafe {
                    shared.raw_instance().get_physical_device_queue_family_properties(physical)
                };
                let open = |reserve_queue: bool| {
                    let reserved = std::cell::Cell::new(None);
                    // SAFETY: features and limits were validated. Only advertised extensions
                    // and at most one extra queue within the requested family's capacity are added.
                    let opened = unsafe {
                        hal.open_with_callback(
                            descriptor.required_features,
                            &descriptor.required_limits,
                            &descriptor.memory_hints,
                            Some(Box::new(|args| {
                                for name in extra {
                                    if !args.extensions.contains(&name) {
                                        args.extensions.push(name);
                                    }
                                }
                                if reserve_queue
                                    && let [queue] = args.queue_create_infos.as_mut_slice()
                                    && queue.queue_count == 1
                                    && queue.flags.is_empty()
                                    && families.get(queue.queue_family_index as usize)
                                        .is_some_and(|family| family.queue_count >= 2)
                                {
                                    *queue = queue.queue_priorities(&[1.0, 1.0]);
                                    reserved.set(Some(queue.queue_family_index));
                                }
                            })),
                        )
                    };
                    (opened, reserved.into_inner())
                };
                let (mut opened, mut reserved) = open(true);
                if opened.is_err() && reserved.take().is_some() {
                    tracing::warn!("could not reserve a Vulkan external release queue");
                    (opened, _) = open(false);
                }
                match opened {
                    Ok(opened) => Some((opened, reserved)),
                    Err(error) => {
                        tracing::warn!(%error, "could not open Vulkan with optional external extensions");
                        None
                    }
                }
            })
        };
        if let Some((opened, reserved)) = opened {
            // SAFETY: opened above on this exact adapter with this descriptor.
            let (device, queue) = unsafe {
                adapter.create_device_from_hal::<wgpu::hal::api::Vulkan>(opened, descriptor)
            }
            .map_err(|error| mondrian_core::MondrianError::GpuInitFailed {
                reason: error.to_string(),
            })?;
            let vulkan_release = reserved.and_then(|family| {
                // SAFETY: the successful callback reserved index 1 in this family.
                // wgpu holds only index 0, and no other code receives index 1.
                match unsafe { VulkanStorageReleaseQueue::new(&device, family) } {
                    Ok(queue) => Some(Arc::new(queue)),
                    Err(error) => {
                        tracing::debug!(%error, "Vulkan external release capability unavailable");
                        None
                    }
                }
            });
            return Ok(OpenedRenderDevice { device, queue, vulkan_release });
        }
    }
    let (device, queue) = adapter.request_device(descriptor).await.map_err(|error| {
        mondrian_core::MondrianError::GpuInitFailed { reason: error.to_string() }
    })?;
    Ok(OpenedRenderDevice {
        device,
        queue,
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        vulkan_release: None,
    })
}

#[cfg(test)]
const TEST_GPU_CONTEXT_CAPACITY: usize = 1;

#[cfg(test)]
static TEST_GPU_CONTEXT_ADMISSION: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());

/// Process-local admission for unit tests that own independent native instances.
/// Acquire before creating the instance, including adapter-only probes.
///
/// The Rust test harness otherwise provisions dozens of native devices at
/// once. That is not representative of product execution, which owns one
/// shared device, and can terminate the test process in the platform driver
/// before an assertion is reported. Device destruction and the following
/// device creation may overlap inside native drivers, so every platform uses
/// one exclusive owner. The permit remains attached to the context so the
/// owner, not test scheduling, releases capacity.
#[cfg(test)]
pub(crate) struct TestGpuContextPermit;

#[cfg(test)]
impl TestGpuContextPermit {
    /// Admit one independently created native test device owner.
    pub(crate) fn acquire() -> Self {
        let (admission, changed) = &TEST_GPU_CONTEXT_ADMISSION;
        let active = match admission.lock() {
            Ok(active) => active,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut active =
            match changed.wait_while(active, |active| *active >= TEST_GPU_CONTEXT_CAPACITY) {
                Ok(active) => active,
                Err(poisoned) => poisoned.into_inner(),
            };
        *active += 1;
        Self
    }
}

#[cfg(test)]
impl Drop for TestGpuContextPermit {
    fn drop(&mut self) {
        let (admission, changed) = &TEST_GPU_CONTEXT_ADMISSION;
        let mut active = match admission.lock() {
            Ok(active) => active,
            Err(poisoned) => poisoned.into_inner(),
        };
        *active = active.saturating_sub(1);
        changed.notify_one();
    }
}

/// Optional wgpu features for native video textures and uploaded YUV planes.
///
/// Only features advertised by the selected adapter are returned, so callers
/// can add the result to `DeviceDescriptor::required_features` without turning
/// an unsupported native-video format into device creation failure.
pub fn native_video_texture_device_features(adapter_features: wgpu::Features) -> wgpu::Features {
    // Metal and compact CPU uploads use separate R16/RG16 planes without
    // advertising the packed TEXTURE_FORMAT_P010 feature. Admit 16-bit plane
    // sampling independently so those production paths retain 10/12-bit data.
    let mut required = adapter_features
        & (wgpu::Features::TEXTURE_FORMAT_NV12
            | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
            | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
    let p010_requirements =
        wgpu::Features::TEXTURE_FORMAT_P010 | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    if adapter_features.contains(p010_requirements) {
        required |= p010_requirements;
    }
    required
}

/// Optional wgpu feature required for OCIO LUTs that request hardware filtering.
///
/// OCIO supplies LUT payloads as 32-bit float textures. Nearest-only LUTs do
/// not need this feature; linear/default/best interpolation does. Requesting it
/// whenever the adapter advertises support keeps one device compatible with
/// every cached color transform without weakening sampler correctness.
pub fn ocio_lut_filtering_device_features(adapter_features: wgpu::Features) -> wgpu::Features {
    adapter_features & wgpu::Features::FLOAT32_FILTERABLE
}

/// Optional subgroup operations used to reduce exact Program Scope atomics.
pub fn program_scopes_device_features(adapter_features: wgpu::Features) -> wgpu::Features {
    adapter_features & wgpu::Features::SUBGROUP
}

/// Request an adapter while preserving native-video import on platforms where
/// the renderer has a backend-specific native import path.
///
/// The [`wgpu::Instance`] already reflects any `WGPU_BACKEND` restriction, so
/// an explicit environment override remains authoritative. On Windows, when
/// more than one backend represents the same physical GPU, a DX12 adapter with
/// native NV12/P010 support is preferred over a Vulkan representation that
/// cannot participate in the D3D12VA same-device path. If enumeration
/// produces no admissible adapter, wgpu's normal request path remains the
/// fallback.
pub async fn request_adapter_with_native_video_preference(
    instance: &wgpu::Instance,
    options: &wgpu::RequestAdapterOptions<'_, '_>,
) -> Result<wgpu::Adapter, wgpu::RequestAdapterError> {
    if !options.force_fallback_adapter {
        let adapters = instance.enumerate_adapters(wgpu::Backends::all()).await;
        if let Some(adapter) = adapters
            .into_iter()
            .filter(|adapter| {
                options
                    .compatible_surface
                    .is_none_or(|surface| adapter.is_surface_supported(surface))
            })
            // Preserve the platform enumeration order on equal ranks.
            // max_by_key selects the last equal element.
            .rev()
            .max_by_key(|adapter| {
                let info = adapter.get_info();
                native_video_adapter_priority(
                    info.backend,
                    adapter.features(),
                    info.device_type,
                    options.power_preference,
                )
            })
        {
            return Ok(adapter);
        }
    }

    instance.request_adapter(options).await
}

fn native_video_adapter_priority(
    backend: wgpu::Backend,
    features: wgpu::Features,
    device_type: wgpu::DeviceType,
    power_preference: wgpu::PowerPreference,
) -> (u8, u8) {
    #[cfg(target_os = "windows")]
    let native_backend = match backend {
        wgpu::Backend::Dx12
            if native_video_texture_device_features(features).intersects(
                wgpu::Features::TEXTURE_FORMAT_NV12 | wgpu::Features::TEXTURE_FORMAT_P010,
            ) =>
        {
            2
        }
        wgpu::Backend::Dx12 => 1,
        _ => 0,
    };
    #[cfg(not(target_os = "windows"))]
    let native_backend = {
        let _ = (backend, features);
        0
    };

    let power = match (power_preference, device_type) {
        (wgpu::PowerPreference::HighPerformance, wgpu::DeviceType::DiscreteGpu)
        | (wgpu::PowerPreference::LowPower, wgpu::DeviceType::IntegratedGpu) => 4,
        (wgpu::PowerPreference::HighPerformance, wgpu::DeviceType::IntegratedGpu)
        | (wgpu::PowerPreference::LowPower, wgpu::DeviceType::DiscreteGpu) => 3,
        (_, wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu) => 2,
        (_, wgpu::DeviceType::Other | wgpu::DeviceType::VirtualGpu) => 1,
        (_, wgpu::DeviceType::Cpu) => 0,
    };
    (native_backend, power)
}
use wgpu;

/// Borrowable native output authority for one logical render device.
#[derive(Clone)]
pub struct NativeEffectFrontier {
    device: mondrian_effects::EffectGpuFrameDevice,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    storage: Arc<dyn std::any::Any + Send + Sync>,
}

impl NativeEffectFrontier {
    #[cfg(target_os = "macos")]
    pub(crate) fn metal(registry_id: std::num::NonZeroU64) -> Self {
        Self {
            device: mondrian_effects::EffectGpuFrameDevice::Metal(registry_id),
        }
    }

    pub(crate) fn device(&self) -> mondrian_effects::EffectGpuFrameDevice {
        self.device
    }

    pub(crate) fn storage(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        return Some(self.storage.clone());
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        None
    }
}

impl std::fmt::Debug for NativeEffectFrontier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeEffectFrontier")
            .field("device", &self.device)
            .finish_non_exhaustive()
    }
}

impl PartialEq for NativeEffectFrontier {
    fn eq(&self, other: &Self) -> bool {
        if self.device != other.device {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        return Arc::ptr_eq(&self.storage, &other.storage);
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        true
    }
}

pub struct GpuContext {
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
    pub adapter: wgpu::Adapter,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    vulkan_release: Option<Arc<VulkanStorageReleaseQueue>>,
    #[cfg(target_os = "windows")]
    dx12_output: std::sync::OnceLock<Option<Arc<crate::dx12_shared_output::Dx12OutputAllocator>>>,
    #[cfg(test)]
    _test_permit: Option<TestGpuContextPermit>,
}

impl GpuContext {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn vulkan_storage_release(&self) -> Option<&VulkanStorageReleaseQueue> {
        self.vulkan_release.as_deref()
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn vulkan_storage_release_owner(&self) -> Option<Arc<VulkanStorageReleaseQueue>> {
        self.vulkan_release.clone()
    }

    #[cfg(target_os = "windows")]
    pub fn dx12_output_allocator(
        &self,
    ) -> Option<Arc<crate::dx12_shared_output::Dx12OutputAllocator>> {
        if self.adapter.get_info().backend != wgpu::Backend::Dx12 {
            return None;
        }
        self.dx12_output
            .get_or_init(|| {
                match crate::dx12_shared_output::Dx12OutputAllocator::new(
                    &self.device,
                    &self.adapter,
                ) {
                    Ok(allocator) => Some(Arc::new(allocator)),
                    Err(error) => {
                        tracing::debug!(%error, "DX12 effect output sharing unavailable");
                        None
                    }
                }
            })
            .clone()
    }

    pub(crate) fn effect_frontier(&self) -> Option<NativeEffectFrontier> {
        let device = self.effect_frontier_device()?;
        #[cfg(target_os = "windows")]
        if matches!(device, mondrian_effects::EffectGpuFrameDevice::Dx12 { .. }) {
            return Some(NativeEffectFrontier { device, storage: self.dx12_output_allocator()? });
        }
        Some(NativeEffectFrontier {
            device,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            storage: self.vulkan_storage_release_owner()?,
        })
    }

    /// Open the render device on the caller's actual adapter and reserve a
    /// Vulkan release queue when supported.
    pub async fn open_on(
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
    ) -> Result<Self> {
        let OpenedRenderDevice {
            device,
            queue,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            vulkan_release,
        } = request_render_device(adapter, descriptor).await?;
        Ok(Self {
            device: Arc::new(device),
            queue: Arc::new(queue),
            adapter: adapter.clone(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            vulkan_release,
            #[cfg(target_os = "windows")]
            dx12_output: std::sync::OnceLock::new(),
            #[cfg(test)]
            _test_permit: None,
        })
    }

    /// Identify the native frontier accepted by this render context.
    pub fn effect_frontier_device(&self) -> Option<mondrian_effects::EffectGpuFrameDevice> {
        #[cfg(target_os = "macos")]
        return metal_device_registry_id(&self.device)
            .map(mondrian_effects::EffectGpuFrameDevice::Metal);
        #[cfg(target_os = "windows")]
        if self.adapter.get_info().backend == wgpu::Backend::Dx12 {
            let allocator = self.dx12_output_allocator()?;
            return Some(mondrian_effects::EffectGpuFrameDevice::Dx12 {
                adapter_luid: allocator.adapter_luid(),
            });
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let capability = self.vulkan_storage_release()?.allocator().capability();
            Some(mondrian_effects::EffectGpuFrameDevice::Vulkan {
                device_uuid: capability.device_uuid,
                driver_uuid: capability.driver_uuid?,
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        None
    }

    /// Create a GpuContext from an existing wgpu device and queue.
    /// Used when sharing the eframe-created device.
    pub fn from_device_queue(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        adapter: wgpu::Adapter,
    ) -> Arc<Self> {
        Arc::new(Self {
            device,
            queue,
            adapter,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            vulkan_release: None,
            #[cfg(target_os = "windows")]
            dx12_output: std::sync::OnceLock::new(),
            #[cfg(test)]
            _test_permit: None,
        })
    }

    /// Creates a new independent GPU context (standalone device).
    /// Used when no external device is available (e.g., tests, export).
    pub async fn new() -> Result<Arc<Self>> {
        Self::new_with_float32_filtering(true).await
    }

    #[cfg(test)]
    pub(crate) async fn new_without_float32_filterable_for_test() -> Result<Arc<Self>> {
        Self::new_with_float32_filtering(false).await
    }

    async fn new_with_float32_filtering(enable: bool) -> Result<Arc<Self>> {
        #[cfg(test)]
        let test_permit = TestGpuContextPermit::acquire();

        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());

        let adapter = request_adapter_with_native_video_preference(
            &instance,
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            },
        )
        .await
        .map_err(|e| mondrian_core::MondrianError::GpuInitFailed {
            reason: format!("找不到合适的 GPU 适配器: {e}"),
        })?;

        tracing::info!("GPU Adapter: {:?}", adapter.get_info());

        let working_texture_features = crate::product_gpu_working_texture_device_features(&adapter)
            .map_err(|error| mondrian_core::MondrianError::GpuInitFailed {
                reason: error.to_string(),
            })?;
        let mut required_features = native_video_texture_device_features(adapter.features())
            | ocio_lut_filtering_device_features(adapter.features())
            | program_scopes_device_features(adapter.features())
            | working_texture_features;
        if !enable {
            required_features.remove(wgpu::Features::FLOAT32_FILTERABLE);
        }
        let device_descriptor = wgpu::DeviceDescriptor {
            required_features,
            ..wgpu::DeviceDescriptor::default()
        };
        #[allow(unused_mut)]
        let mut context = Self::open_on(&adapter, &device_descriptor).await?;
        #[cfg(test)]
        {
            eprintln!(
                "wgpu test context: test={:?} adapter={:?} enabled_features={:?} dx12_compiler_policy={:?}",
                std::thread::current().name(),
                adapter.get_info(),
                context.device.features(),
                wgpu::Dx12Compiler::from_env().unwrap_or_default(),
            );
            context._test_permit = Some(test_permit);
        }
        Ok(Arc::new(context))
    }
}

/// The physical registry identity of the actual Metal renderer device.
#[cfg(target_os = "macos")]
pub fn metal_device_registry_id(device: &wgpu::Device) -> Option<std::num::NonZeroU64> {
    use objc2_metal::MTLDevice;
    // SAFETY: only query immutable device identity while the HAL guard is live.
    let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }?;
    std::num::NonZeroU64::new(hal.raw_device().registryID())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "windows")]
    use super::native_video_adapter_priority;
    use super::{
        native_video_texture_device_features, ocio_lut_filtering_device_features,
        program_scopes_device_features,
    };

    #[test]
    fn ocio_lut_filtering_feature_is_requested_only_when_supported() {
        assert!(ocio_lut_filtering_device_features(wgpu::Features::empty()).is_empty());
        assert_eq!(
            ocio_lut_filtering_device_features(
                wgpu::Features::FLOAT32_FILTERABLE | wgpu::Features::TIMESTAMP_QUERY,
            ),
            wgpu::Features::FLOAT32_FILTERABLE
        );
    }

    #[test]
    fn program_scope_subgroups_are_requested_only_when_supported() {
        assert!(program_scopes_device_features(wgpu::Features::empty()).is_empty());
        assert_eq!(
            program_scopes_device_features(
                wgpu::Features::SUBGROUP | wgpu::Features::TIMESTAMP_QUERY,
            ),
            wgpu::Features::SUBGROUP
        );
    }

    #[test]
    fn native_video_device_features_request_only_supported_formats() {
        let unrelated = wgpu::Features::TIMESTAMP_QUERY;
        assert_eq!(
            native_video_texture_device_features(unrelated),
            wgpu::Features::empty()
        );
        assert_eq!(
            native_video_texture_device_features(
                unrelated
                    | wgpu::Features::TEXTURE_FORMAT_NV12
                    | wgpu::Features::TEXTURE_FORMAT_P010
                    | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
                    | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF,
            ),
            wgpu::Features::TEXTURE_FORMAT_NV12
                | wgpu::Features::TEXTURE_FORMAT_P010
                | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
                | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF
        );
    }

    #[test]
    fn sixteen_bit_planes_do_not_require_a_packed_p010_texture() {
        let supported = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        let requested = native_video_texture_device_features(supported);
        assert!(requested.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM));
        assert!(!requested.contains(wgpu::Features::TEXTURE_FORMAT_P010));
    }

    #[test]
    fn p010_is_not_enabled_without_required_16_bit_plane_view_feature() {
        assert_eq!(
            native_video_texture_device_features(wgpu::Features::TEXTURE_FORMAT_P010),
            wgpu::Features::empty()
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_dx12_native_video_adapter_outranks_other_backend_representations() {
        let native_dx12 = native_video_adapter_priority(
            wgpu::Backend::Dx12,
            wgpu::Features::TEXTURE_FORMAT_P010 | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::PowerPreference::HighPerformance,
        );
        let discrete_vulkan = native_video_adapter_priority(
            wgpu::Backend::Vulkan,
            wgpu::Features::empty(),
            wgpu::DeviceType::DiscreteGpu,
            wgpu::PowerPreference::HighPerformance,
        );
        assert!(native_dx12 > discrete_vulkan);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_native_video_formats_outrank_dx12_without_import_support() {
        let native_dx12 = native_video_adapter_priority(
            wgpu::Backend::Dx12,
            wgpu::Features::TEXTURE_FORMAT_NV12,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::PowerPreference::HighPerformance,
        );
        let plain_dx12 = native_video_adapter_priority(
            wgpu::Backend::Dx12,
            wgpu::Features::empty(),
            wgpu::DeviceType::DiscreteGpu,
            wgpu::PowerPreference::HighPerformance,
        );
        assert!(native_dx12 > plain_dx12);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn real_adapter_selection_uses_dx12_when_native_video_formats_are_available() {
        let _gpu_permit = super::TestGpuContextPermit::acquire();
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let has_native_dx12 = instance
            .enumerate_adapters(wgpu::Backends::all())
            .await
            .into_iter()
            .any(|adapter| {
                adapter.get_info().backend == wgpu::Backend::Dx12
                    && adapter.features().intersects(
                        wgpu::Features::TEXTURE_FORMAT_NV12 | wgpu::Features::TEXTURE_FORMAT_P010,
                    )
            });
        let adapter = super::request_adapter_with_native_video_preference(
            &instance,
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            },
        )
        .await
        .expect("real GPU adapter");

        if has_native_dx12 {
            assert_eq!(adapter.get_info().backend, wgpu::Backend::Dx12);
            assert!(adapter.features().intersects(
                wgpu::Features::TEXTURE_FORMAT_NV12 | wgpu::Features::TEXTURE_FORMAT_P010
            ));
        }
    }
}
