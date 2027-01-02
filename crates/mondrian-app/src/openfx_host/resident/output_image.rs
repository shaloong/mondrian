//! Native image publication through the original invocation and parent-owned backing.
use super::*;
use crate::openfx_host::OpenFxClipComponent;
use mondrian_core::ColorFrameAlpha;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use mondrian_renderer::context::{
    VulkanOpaqueHandleKind, VulkanOpaqueStorageError, VulkanOpaqueStoragePlan,
    VulkanReleasedStorage, VulkanStorageReleaseQueue, VulkanStorageReleaseReservation,
};
#[cfg(target_os = "windows")]
use std::os::windows::io::AsHandle;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NativeOpenClBufferInterop {
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    import_handle: u32,
    dx12_adapter_luid: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OpenClImportHandle {
    OpaqueFd,
    OpaqueWin32,
    GlOpaqueFd,
    GlOpaqueWin32,
    Dx12Texture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenClBufferInterop {
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    import_handle: OpenClImportHandle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dx12_adapter_luid: Option<std::num::NonZeroU64>,
}

impl OpenClBufferInterop {
    fn from_native(raw: NativeOpenClBufferInterop) -> Result<Option<Self>, OpenFxHostError> {
        let import_handle = match raw.import_handle {
            0 if raw.device_uuid == [0; 16]
                && raw.driver_uuid == [0; 16]
                && raw.dx12_adapter_luid == 0 =>
            {
                return Ok(None)
            }
            1 => OpenClImportHandle::OpaqueFd,
            2 => OpenClImportHandle::OpaqueWin32,
            3 => OpenClImportHandle::GlOpaqueFd,
            4 => OpenClImportHandle::GlOpaqueWin32,
            5 => OpenClImportHandle::Dx12Texture,
            _ => return Err(invalid("invalid OpenCL buffer import handle")),
        };
        Ok(Some(Self {
            device_uuid: raw.device_uuid,
            driver_uuid: raw.driver_uuid,
            import_handle,
            dx12_adapter_luid: std::num::NonZeroU64::new(raw.dx12_adapter_luid),
        }))
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn native(self) -> NativeOpenClBufferInterop {
        NativeOpenClBufferInterop {
            device_uuid: self.device_uuid,
            driver_uuid: self.driver_uuid,
            import_handle: match self.import_handle {
                OpenClImportHandle::OpaqueFd => 1,
                OpenClImportHandle::OpaqueWin32 => 2,
                OpenClImportHandle::GlOpaqueFd => 3,
                OpenClImportHandle::GlOpaqueWin32 => 4,
                OpenClImportHandle::Dx12Texture => 5,
            },
            dx12_adapter_luid: self.dx12_adapter_luid.map_or(0, std::num::NonZeroU64::get),
        }
    }

    fn validate(self) -> Result<(), OpenFxHostError> {
        let platform_accepts = match self.import_handle {
            OpenClImportHandle::OpaqueFd | OpenClImportHandle::GlOpaqueFd => {
                cfg!(target_os = "linux")
            }
            OpenClImportHandle::OpaqueWin32
            | OpenClImportHandle::GlOpaqueWin32
            | OpenClImportHandle::Dx12Texture => cfg!(target_os = "windows"),
        };
        let valid_identity = match self.import_handle {
            OpenClImportHandle::Dx12Texture => {
                self.device_uuid == [0; 16]
                    && self.driver_uuid == [0; 16]
                    && self.dx12_adapter_luid.is_some()
            }
            _ => {
                self.device_uuid != [0; 16]
                    && self.driver_uuid != [0; 16]
                    && self.dx12_adapter_luid.is_none()
            }
        };
        if !platform_accepts || !valid_identity {
            return Err(invalid("invalid OpenCL buffer import identity or platform"));
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NativeImageSpec {
    domain: NativeOutputDomain,
    bounds: [c_int; 4],
    bytes: usize,
    row_bytes: usize,
    alpha: c_int,
    components: c_int,
    depth: c_int,
    device_source_depth: c_int,
    backend_bytes: usize,
    metal_device_registry_id: u64,
    opencl_buffer_interop: NativeOpenClBufferInterop,
}
#[repr(C)]
struct NativeOpenClOutput {
    identity: NativeOpenClBufferInterop,
    memory: usize,
    semaphore: usize,
    allocation_bytes: usize,
    dedicated: u32,
}

#[repr(C)]
struct NativeTargetProvider {
    context: *const c_void,
    acquire: unsafe extern "C" fn(
        *const c_void,
        *const NativeImageSpec,
        *mut *mut c_void,
        usize,
        *mut usize,
    ) -> c_int,
    requested_region: *const [c_int; 4],
    backing_fd: Option<unsafe extern "C" fn(*const c_void) -> c_int>,
    metal_surface: Option<unsafe extern "C" fn(*const c_void) -> *mut c_void>,
    opencl_output: Option<unsafe extern "C" fn(*const c_void) -> *const NativeOpenClOutput>,
}
unsafe extern "C" {
    fn mondrian_openfx_session_render_image(
        session: *mut c_void,
        input: *const c_void,
        bytes: usize,
        info: *const NativeFrameInfo,
        parameters: *const NativeParameter,
        count: c_int,
        report: *mut NativeRenderReport,
        control: *const NativeInvocationControl,
        diagnostic: *mut child_diagnostic::NativeRenderDiagnostic,
        sources: *const NativeSourceFrame,
        source_count: usize,
        provider: *const NativeSourceProvider,
        inputs: *const NativeNamedInput,
        input_count: usize,
        target: *const NativeTargetProvider,
        image: *mut NativeImageSpec,
    ) -> c_int;
}

/// Bounds on the original, bottom-up OpenFX pixel plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ImageCoverage {
    Full,
    PixelBounds([i32; 4]),
}
impl ImageCoverage {
    pub(super) fn validate(self) -> Result<(), OpenFxHostError> {
        if let Self::PixelBounds([x1, y1, x2, y2]) = self
            && (x1 > x2 || y1 > y2)
        {
            return Err(invalid("Output pixel bounds are reversed"));
        }
        Ok(())
    }

    pub(super) fn validate_spec(self, spec: ImageSpec) -> Result<(), OpenFxHostError> {
        self.validate()?;
        spec.validate()?;
        let [x1, y1, x2, y2] = spec.domain.pixel_region();
        let expected = match self {
            Self::Full => [x1, y1, x2, y2],
            Self::PixelBounds([a, b, c, d]) => {
                let area = [x1.max(a), y1.max(b), x2.min(c), y2.min(d)];
                if area[0] < area[2] && area[1] < area[3] {
                    area
                } else {
                    [0; 4]
                }
            }
        };
        if spec.bounds != expected {
            return Err(invalid(
                "Output target does not match the requested coverage",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ImageSpec {
    domain: OpenFxOutputDomain,
    bounds: [i32; 4],
    bytes: usize,
    row_bytes: usize,
    components: OpenFxClipComponent,
    depth: NativePixelDepth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_source_depth: Option<NativePixelDepth>,
    backend_bytes: usize,
    metal_device_registry_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opencl_buffer_interop: Option<OpenClBufferInterop>,
}
impl ImageSpec {
    fn for_full_support(domain: OpenFxOutputDomain) -> Result<Self, OpenFxHostError> {
        domain.validate()?;
        // This is the existing full-CPU target policy, not an OFX-wide claim
        // that image allocation bounds must equal support. Native targets are
        // admitted against this same policy by validate(). No grid is rounded here.
        let mut spec = Self {
            domain,
            bounds: domain.pixel_region(),
            bytes: 0,
            row_bytes: 0,
            components: OpenFxClipComponent::Rgba,
            depth: NativePixelDepth::Float,
            device_source_depth: None,
            backend_bytes: 0,
            metal_device_registry_id: 0,
            opencl_buffer_interop: None,
        };
        if spec.bounds != [0; 4] {
            let extent = spec.extent()?;
            let count = (extent.width() as usize)
                .checked_mul(extent.height() as usize)
                .ok_or_else(|| invalid("complete image size overflows"))?;
            spec.bytes = validate_frame(extent.width(), extent.height(), count)?;
            spec.row_bytes = extent.width() as usize * std::mem::size_of::<[f32; 4]>();
        }
        spec.validate()?;
        Ok(spec)
    }
    fn from_native(
        value: NativeImageSpec,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, OpenFxHostError> {
        let alpha = match value.alpha {
            0 => mondrian_core::ColorFrameAlpha::StraightFloat,
            1 => mondrian_core::ColorFrameAlpha::PremultipliedFloat,
            2 => mondrian_core::ColorFrameAlpha::Opaque,
            _ => return Err(invalid("complete image has invalid alpha")),
        };
        let components = OpenFxClipComponent::from_native(value.components)
            .ok_or_else(|| invalid("complete image has invalid native components"))?;
        let value = Self {
            domain: OpenFxOutputDomain::from_native(value.domain, alpha, sampling)?,
            bounds: value.bounds,
            bytes: value.bytes,
            row_bytes: value.row_bytes,
            components,
            depth: NativePixelDepth::from_native(value.depth)
                .ok_or_else(|| invalid("complete image has invalid native depth"))?,
            device_source_depth: match value.device_source_depth {
                0 => None,
                depth => Some(
                    NativePixelDepth::from_native(depth)
                        .ok_or_else(|| invalid("complete image has invalid device Source depth"))?,
                ),
            },
            backend_bytes: value.backend_bytes,
            metal_device_registry_id: value.metal_device_registry_id,
            opencl_buffer_interop: OpenClBufferInterop::from_native(value.opencl_buffer_interop)?,
        };
        value.validate()?;
        Ok(value)
    }
    pub(super) fn validate(self) -> Result<(), OpenFxHostError> {
        self.domain.validate()?;
        let alpha = self.domain.alpha();
        if (self.components == OpenFxClipComponent::Rgb && alpha != ColorFrameAlpha::Opaque)
            || (self.components == OpenFxClipComponent::Alpha
                && alpha != ColorFrameAlpha::StraightFloat)
        {
            return Err(invalid(
                "complete image components disagree with alpha representation",
            ));
        }
        if self.bounds == [0; 4] {
            if self.bytes != 0
                || self.row_bytes != 0
                || self.backend_bytes != 0
                || self.device_source_depth.is_some()
                || self.metal_device_registry_id != 0
                || self.opencl_buffer_interop.is_some()
            {
                return Err(invalid("empty image owns pixel storage"));
            }
            return Ok(());
        }
        let [x1, y1, x2, y2] = self.domain.pixel_region();
        if self.bounds[0] < x1 || self.bounds[1] < y1 || self.bounds[2] > x2 || self.bounds[3] > y2
        {
            return Err(invalid("Output target extends beyond the selected support"));
        }
        let extent = self.extent()?;
        let count = (extent.width() as usize)
            .checked_mul(extent.height() as usize)
            .ok_or_else(|| invalid("complete image size overflows"))?;
        validate_frame(extent.width(), extent.height(), count)?;
        let pixel_bytes = self.depth.pixel_bytes(self.components);
        if count.checked_mul(pixel_bytes) != Some(self.bytes)
            || (extent.width() as usize).checked_mul(pixel_bytes) != Some(self.row_bytes)
        {
            return Err(invalid("complete image bounds/stride/storage disagree"));
        }
        if (self.metal_device_registry_id != 0 || self.opencl_buffer_interop.is_some())
            && (self.bounds != self.domain.pixel_region()
                || self.components != OpenFxClipComponent::Rgba
                || self.depth != NativePixelDepth::Float
                || self.device_source_depth.is_none())
        {
            return Err(invalid(
                "native GPU capability requires a complete Float32 RGBA image",
            ));
        }
        if let Some(opencl) = self.opencl_buffer_interop {
            opencl.validate()?;
            if self.metal_device_registry_id != 0 {
                return Err(invalid("image advertises two native GPU backends"));
            }
        }
        if self.device_source_depth.is_some() || self.backend_bytes != 0 {
            let planes = self.device_planes()?;
            if ![
                OpenFxRenderBackend::MetalBuffers,
                OpenFxRenderBackend::OpenClBuffers,
            ]
            .into_iter()
            .any(|backend| self.expected_device_bytes(backend, planes) == Some(self.backend_bytes))
            {
                return Err(invalid("invalid backend image working storage"));
            }
        }
        Ok(())
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(super) fn validate_opencl_allocation(
        self,
        allocation_bytes: usize,
    ) -> Result<(), OpenFxHostError> {
        if self.opencl_buffer_interop.is_none() || self.bytes == 0 || allocation_bytes < self.bytes
        {
            return Err(invalid("OpenCL loan does not cover the requested output"));
        }
        // request_output already validated layout, interop identity and platform.
        self.validate_backend(OpenFxRenderBackend::OpenClBuffers)
    }

    fn extent(self) -> Result<mondrian_effects::EffectFrameExtent, OpenFxHostError> {
        let axis = |start, end| {
            u32::try_from(i64::from(end) - i64::from(start))
                .ok()
                .filter(|v| *v != 0)
                .ok_or_else(|| invalid("complete image has invalid bounds"))
        };
        Ok(mondrian_effects::EffectFrameExtent::new(
            axis(self.bounds[0], self.bounds[2])?,
            axis(self.bounds[1], self.bounds[3])?,
        ))
    }
    pub(super) fn sampling(self) -> mondrian_core::ImageSampling {
        self.domain.sampling()
    }
    pub(super) fn alpha(self) -> mondrian_core::ColorFrameAlpha {
        self.domain.alpha()
    }
    fn device_planes(self) -> Result<(usize, usize), OpenFxHostError> {
        let gpu_depth = |depth| matches!(depth, NativePixelDepth::Half | NativePixelDepth::Float);
        let source = self
            .device_source_depth
            .filter(|depth| gpu_depth(*depth))
            .ok_or_else(|| invalid("complete image has no supported device Source depth"))?;
        if self.components != OpenFxClipComponent::Rgba || !gpu_depth(self.depth) {
            return Err(invalid(
                "complete image has an unsupported device Output layout",
            ));
        }
        // Device Filter admission binds both planes to the same full viewport.
        // Regional publication can carry fewer bytes than these allocations.
        let pixels = Self::for_full_support(self.domain)?.bytes / size_of::<[f32; 4]>();
        Ok((
            pixels * source.pixel_bytes(self.components),
            pixels * self.depth.pixel_bytes(self.components),
        ))
    }

    fn expected_device_bytes(
        self,
        backend: OpenFxRenderBackend,
        (source, output): (usize, usize),
    ) -> Option<usize> {
        if backend == OpenFxRenderBackend::OpenClBuffers
            && self.bounds == self.domain.pixel_region()
            && self.bytes >= source / self.extent().ok()?.height() as usize
        {
            source.checked_add(output)
        } else {
            backend.device_staging_bytes(source, output)
        }
    }

    pub(super) fn validate_backend(
        self,
        backend: OpenFxRenderBackend,
    ) -> Result<(), OpenFxHostError> {
        let matches_backend = if self.is_empty() || backend == OpenFxRenderBackend::Cpu {
            self.backend_bytes == 0 && self.device_source_depth.is_none()
        } else {
            self.expected_device_bytes(backend, self.device_planes()?) == Some(self.backend_bytes)
        };
        if !matches_backend
            || (self.metal_device_registry_id != 0 && backend != OpenFxRenderBackend::MetalBuffers)
            || (self.opencl_buffer_interop.is_some()
                && backend != OpenFxRenderBackend::OpenClBuffers)
        {
            return Err(invalid(
                "output working storage disagrees with the selected backend",
            ));
        }
        Ok(())
    }

    pub(super) fn required_bytes(self) -> Result<usize, OpenFxHostError> {
        self.required_bytes_with_backing(self.backing_charge()?, self.graph_pixel_bytes())
    }

    pub(super) fn required_bytes_with_backing(
        self,
        backing_bytes: usize,
        cpu_copy_bytes: usize,
    ) -> Result<usize, OpenFxHostError> {
        self.validate()?;
        // Regional CPU staging enters the same grant separately, when the
        // native adapter knows the pages or full-stride backing it will expose.
        backing_bytes
            .checked_add(cpu_copy_bytes)
            .and_then(|n| n.checked_add(self.backend_bytes))
            .and_then(|n| n.checked_add(8192 + std::mem::size_of::<Pending>()))
            .ok_or_else(|| invalid("complete image working storage overflows"))
    }
    pub(super) fn backend_bytes(self) -> usize {
        self.backend_bytes
    }

    pub(super) fn needs_cpu_staging(self) -> bool {
        self.backend_bytes == 0 && !self.is_empty() && self.bounds != self.domain.pixel_region()
    }

    pub(super) fn raster_byte_len(self) -> usize {
        self.bytes
    }

    pub(super) fn backing_charge(self) -> Result<usize, OpenFxHostError> {
        output_backing_charge(self.bytes)
    }

    // ImageSpecs are validated before sizing either allocation. Only the
    // expanded Float32 RGBA frame is transferred to the graph.
    pub(super) fn graph_pixel_bytes(self) -> usize {
        self.bytes / self.depth.pixel_bytes(self.components) * size_of::<[f32; 4]>()
    }
    pub(super) fn is_empty(self) -> bool {
        self.bytes == 0
    }
    pub(super) fn origin(self, height: u32) -> Result<[i32; 2], OpenFxHostError> {
        Ok([
            self.bounds[0],
            i32::try_from(i64::from(height) - i64::from(self.bounds[3]))
                .map_err(|_| invalid("complete image origin exceeds raster coordinates"))?,
        ])
    }
}

/// Metadata for packed CPU Float RGBA output.
///
/// Support and selected allocation bounds are separate facts. This value owns
/// no pixels, native instance, resource grant or permission to execute. A later
/// render must still use the original owner and validate its actual result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenFxImageLayout {
    domain: OpenFxOutputDomain,
    bounds: [i32; 4],
    format: mondrian_effects::EffectValueFormat,
    raster: Option<(mondrian_effects::EffectFrameExtent, [i32; 2])>,
}
impl OpenFxImageLayout {
    pub(super) fn from_domain(
        domain: OpenFxOutputDomain,
        height: u32,
        format: mondrian_effects::EffectValueFormat,
    ) -> Result<Self, OpenFxHostError> {
        Self::from_spec(ImageSpec::for_full_support(domain)?, height, format)
    }
    fn from_spec(
        spec: ImageSpec,
        height: u32,
        format: mondrian_effects::EffectValueFormat,
    ) -> Result<Self, OpenFxHostError> {
        spec.validate()?;
        let raster = if spec.is_empty() {
            None
        } else {
            Some((spec.extent()?, spec.origin(height)?))
        };
        Ok(Self {
            domain: spec.domain,
            bounds: spec.bounds,
            format: format.with_alpha(spec.alpha()),
            raster,
        })
    }
    pub fn domain(&self) -> OpenFxOutputDomain {
        self.domain
    }
    /// Selected allocation bounds in OFX's upwards-Y pixel coordinates.
    pub fn pixel_bounds(&self) -> [i32; 4] {
        self.bounds
    }
    pub fn format(&self) -> mondrian_effects::EffectValueFormat {
        self.format
    }
    /// Nonempty allocation extent and top-left origin on the original producer
    /// raster plane. Empty support has no raster or synthetic origin.
    pub fn raster(&self) -> Option<(mondrian_effects::EffectFrameExtent, [i32; 2])> {
        self.raster
    }
    /// Packed graph RGBA row stride, zero when no raster exists.
    pub fn row_bytes(&self) -> usize {
        self.raster.map_or(0, |(extent, _)| {
            extent.width() as usize * std::mem::size_of::<[f32; 4]>()
        })
    }
    /// Graph RGBA pixel storage, excluding invocation backing and transport.
    pub fn pixel_bytes(&self) -> usize {
        self.raster.map_or(0, |(extent, _)| extent.height() as usize * self.row_bytes())
    }
}

/// Actual native publication. Empty coverage retains the full domain without allocating pixels.
#[derive(Debug)]
pub struct OpenFxProducedImage {
    spec: ImageSpec,
    format: mondrian_effects::EffectValueFormat,
    image: Option<(EffectFloatFrame, [i32; 2])>,
}
impl OpenFxProducedImage {
    /// Actual layout, for comparison with a prior metadata query. Returned
    /// pixels retain their own ownership independently of either metadata value.
    pub fn layout(&self) -> OpenFxImageLayout {
        OpenFxImageLayout {
            domain: self.spec.domain,
            bounds: self.spec.bounds,
            format: self.format,
            raster: self.image.as_ref().map(|(frame, origin)| (frame.extent(), *origin)),
        }
    }
    pub(crate) fn complete_layout(
        &self,
        reference_height: u32,
    ) -> Result<OpenFxImageLayout, OpenFxHostError> {
        OpenFxImageLayout::from_domain(self.spec.domain, reference_height, self.format)
    }

    pub fn domain(&self) -> OpenFxOutputDomain {
        self.spec.domain
    }
    pub fn pixel_bounds(&self) -> [i32; 4] {
        self.spec.bounds
    }
    pub fn format(&self) -> mondrian_effects::EffectValueFormat {
        self.format
    }
    /// Top-down pixels and their origin on the original producer's raster plane.
    pub fn image(&self) -> Option<(&EffectFloatFrame, [i32; 2])> {
        self.image.as_ref().map(|(f, o)| (f, *o))
    }
    pub fn into_image(self) -> Option<(EffectFloatFrame, [i32; 2])> {
        self.image
    }
}

pub(super) use super::writable_attachment::TargetReply;
use super::writable_attachment::{retained_charge as output_backing_charge, WritableAttachment};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageTarget {
    Raster,
    #[cfg(target_os = "macos")]
    PreferMetal(mondrian_effects::EffectGpuFrontierRequest),
}

pub(crate) enum OpenFxImageDelivery {
    Raster(OpenFxProducedImage),
    #[cfg(target_os = "macos")]
    Metal(OpenFxSettledMetalImage),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Vulkan(OpenFxSettledVulkanImage),
    #[cfg(target_os = "windows")]
    Dx12 {
        layout: OpenFxImageLayout,
        bytes: usize,
        source: mondrian_renderer::dx12_shared_frame::Dx12SharedFrameSource,
    },
}

/// Native output authority from the renderer consuming this invocation.
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[derive(Clone)]
pub(crate) enum OpenClRendererOutput {
    Vulkan(std::sync::Arc<VulkanStorageReleaseQueue>),
    #[cfg(target_os = "windows")]
    Dx12(std::sync::Arc<mondrian_renderer::dx12_shared_output::Dx12OutputAllocator>),
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[derive(Clone)]
pub(crate) struct OpenClOutputOffer {
    pub(crate) storage: OpenClRendererOutput,
    pub(crate) max_retained_bytes: usize,
    pub(crate) extent: mondrian_effects::EffectFrameExtent,
    pub(crate) source_format: mondrian_effects::EffectPlannedValueFormat,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) struct OpenFxSettledVulkanImage {
    pub(crate) layout: OpenFxImageLayout,
    // The matching terminal packet proves the native producer returned the semaphore.
    storage: VulkanReleasedStorage,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl OpenFxSettledVulkanImage {
    pub(crate) fn into_renderer_source(
        self,
    ) -> mondrian_renderer::vulkan_shared_frame::VulkanSharedFrameSource {
        // SAFETY: construction requires the exact native terminal packet
        // proving initialized contents and return of this original semaphore.
        unsafe {
            mondrian_renderer::vulkan_shared_frame::VulkanSharedFrameSource::from_returned(
                self.storage,
            )
        }
    }
}

/// Selects the allocation charged during the original native OutputNeeded exchange.
pub(super) enum TargetStorage<'a> {
    Raster(&'a ImageSpec),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Vulkan {
        spec: &'a ImageSpec,
        plan: VulkanOpaqueStoragePlan,
        reservation: VulkanStorageReleaseReservation<'a>,
    },
    #[cfg(target_os = "windows")]
    Dx12 {
        spec: &'a ImageSpec,
        plan: mondrian_renderer::dx12_shared_output::Dx12OutputPlan,
    },
    #[cfg(target_os = "macos")]
    Metal {
        spec: &'a ImageSpec,
        layout: metal_surface::Layout,
        request: mondrian_effects::EffectGpuFrontierRequest,
    },
}

impl<'a> TargetStorage<'a> {
    pub(super) fn plan(
        spec: &'a ImageSpec,
        action: FrameAction,
        height: u32,
        source_format: mondrian_effects::EffectValueFormat,
        #[cfg(any(target_os = "linux", target_os = "windows"))] offer: Option<
            &'a OpenClOutputOffer,
        >,
    ) -> Result<Self, OpenFxHostError> {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if let FrameAction::Image(ImageCoverage::Full, _) = action
            && let (Some(interop), Some(offer)) = (spec.opencl_buffer_interop, offer)
            && spec.origin(height)? == [0, 0]
            && spec.extent()? == offer.extent
            && offer.source_format.admits(source_format)
        {
            match &offer.storage {
                OpenClRendererOutput::Vulkan(release) => {
                    let allocator = release.allocator();
                    let capability = allocator.capability();
                    let handle = match capability.handle_kind {
                        VulkanOpaqueHandleKind::Fd => OpenClImportHandle::GlOpaqueFd,
                        VulkanOpaqueHandleKind::Win32Nt => OpenClImportHandle::GlOpaqueWin32,
                    };
                    if interop.import_handle == handle
                        && interop.device_uuid == capability.device_uuid
                        && Some(interop.driver_uuid) == capability.driver_uuid
                    {
                        // Choose the backing before charging the invocation. A busy
                        // queue can use the regular raster grant in this same Render.
                        let Some(reservation) = release
                            .try_reserve()
                            .map_err(|error| unavailable(error.to_string()))?
                        else {
                            return Ok(Self::Raster(spec));
                        };
                        match allocator.plan(spec.bytes as u64) {
                            Ok(plan)
                                if plan.required_bytes() <= offer.max_retained_bytes as u64 =>
                            {
                                return Ok(Self::Vulkan { spec, plan, reservation });
                            }
                            Ok(_) | Err(VulkanOpaqueStorageError::Extent) => {}
                            Err(error) => return Err(unavailable(error.to_string())),
                        }
                    }
                }
                #[cfg(target_os = "windows")]
                OpenClRendererOutput::Dx12(allocator) => {
                    if interop.import_handle == OpenClImportHandle::Dx12Texture
                        && interop.dx12_adapter_luid == Some(allocator.adapter_luid())
                    {
                        let plan = allocator
                            .plan(offer.extent.width(), offer.extent.height())
                            .map_err(|error| unavailable(error.to_string()))?;
                        if plan.allocation_bytes() <= offer.max_retained_bytes as u64 {
                            return Ok(Self::Dx12 { spec, plan });
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let FrameAction::Image(ImageCoverage::Full, ImageTarget::PreferMetal(target)) = action
            && std::num::NonZeroU64::new(spec.metal_device_registry_id)
                .map(mondrian_effects::EffectGpuFrameDevice::Metal)
                == Some(target.device())
            && target.transfer().source_format().admits(source_format)
            && spec.origin(height)? == [0, 0]
            && spec.extent()? == target.extent()
        {
            let layout = metal_surface::Layout::plan(target.extent())?;
            if layout.allocation_bytes() <= target.max_retained_bytes() {
                return Ok(Self::Metal { spec, layout, request: target });
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (action, height, source_format);
        Ok(Self::Raster(spec))
    }

    pub(super) fn is_raster(&self) -> bool {
        matches!(self, Self::Raster(_))
    }

    pub(super) fn allows_device_retention(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if matches!(self, Self::Vulkan { .. }) {
            return false;
        }
        #[cfg(target_os = "windows")]
        if matches!(self, Self::Dx12 { .. }) {
            return false;
        }
        true
    }

    pub(super) fn backing_charge(&self) -> Result<usize, OpenFxHostError> {
        match self {
            Self::Raster(spec) => spec.backing_charge(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::Vulkan { plan, .. } => Ok(plan.required_bytes() as usize),
            #[cfg(target_os = "windows")]
            Self::Dx12 { plan, .. } => Ok(plan.allocation_bytes() as usize),
            #[cfg(target_os = "macos")]
            Self::Metal { layout, .. } => Ok(layout.allocation_bytes()),
        }
    }

    pub(super) fn output_copy_scratch_charge(&self) -> usize {
        // The private CL image has the same Float32 resource envelope as the
        // shareable texture. Charge it through this render's original budget.
        #[cfg(target_os = "windows")]
        if let Self::Dx12 { plan, .. } = self {
            return plan.allocation_bytes() as usize;
        }
        0
    }

    pub(super) fn acquire(
        self,
        backing: Option<std::sync::Arc<WritableAttachment>>,
        retain_as: Option<(super::image_scratch::OpenFxImageScratch, usize)>,
        services: &mut dyn source_input::RenderOwner,
        deadline: Instant,
    ) -> Result<Pending, OpenFxHostError> {
        let mut checkpoint = || {
            check_owner(
                &mut || services.observe(OpenFxRenderObservation::Checkpoint).map(|_| ()),
                deadline,
            )
        };
        match self {
            Self::Raster(spec) => {
                PendingRaster::acquire(*spec, backing, retain_as, &mut checkpoint)
                    .map(Pending::Raster)
            }
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::Vulkan { spec, plan, reservation } => {
                checkpoint()?;
                let required = plan.required_bytes();
                let storage =
                    reservation.release(plan, required, deadline).map_err(|error| match error {
                        VulkanOpaqueStorageError::ReleaseDeadline => {
                            OpenFxHostError::DeadlineExceeded
                        }
                        other => unavailable(other.to_string()),
                    })?;
                Ok(Pending::Vulkan { spec: *spec, storage })
            }
            #[cfg(target_os = "windows")]
            Self::Dx12 { spec, plan } => {
                checkpoint()?;
                let bytes = plan.allocation_bytes();
                let storage =
                    plan.allocate(bytes).map_err(|error| unavailable(error.to_string()))?;
                Ok(Pending::Dx12 { spec: *spec, storage })
            }
            #[cfg(target_os = "macos")]
            Self::Metal { spec, layout, request } => {
                checkpoint()?;
                let surface = layout.acquire().ok_or_else(|| {
                    OpenFxHostError::HostResourceRefused(
                        mondrian_effects::EffectProcessorHostResourceRefusal::OutputAllocation {
                            required_bytes: layout.allocation_bytes(),
                        },
                    )
                })?;
                checkpoint()?;
                Ok(Pending::Metal {
                    spec: *spec,
                    surface,
                    request,
                    bytes: layout.allocation_bytes(),
                })
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Debug)]
pub(crate) struct OpenFxSettledMetalImage {
    pub(crate) layout: OpenFxImageLayout,
    // Bottom-up raw pixels. The renderer must admit them before publishing.
    surface: metal_surface::Surface,
    request: mondrian_effects::EffectGpuFrontierRequest,
    bytes: usize,
}

#[cfg(target_os = "macos")]
impl OpenFxSettledMetalImage {
    pub(crate) const fn request(&self) -> mondrian_effects::EffectGpuFrontierRequest {
        self.request
    }
    pub(crate) const fn retained_bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn into_renderer_source(
        self,
    ) -> mondrian_renderer::metal_shared_frame::MetalSharedFrameSource {
        let raw = self.surface.into_raw();
        // SAFETY: the matched native terminal settled the GPU writes. This
        // consumes our only retain and transfers it to the renderer's owner.
        unsafe { mondrian_renderer::metal_shared_frame::MetalSharedFrameSource::from_retained(raw) }
    }
}

#[derive(Debug)]
pub(super) enum Pending {
    Raster(PendingRaster),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Vulkan {
        spec: ImageSpec,
        storage: VulkanReleasedStorage,
    },
    #[cfg(target_os = "windows")]
    Dx12 {
        spec: ImageSpec,
        storage: mondrian_renderer::dx12_shared_output::Dx12OutputLoan,
    },
    #[cfg(target_os = "macos")]
    Metal {
        spec: ImageSpec,
        surface: metal_surface::Surface,
        request: mondrian_effects::EffectGpuFrontierRequest,
        bytes: usize,
    },
}

impl Pending {
    /// Foreign GPU writes may outlive an unsuccessful Render response.
    pub(super) fn external_spec(&self) -> Option<&ImageSpec> {
        match self {
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::Vulkan { spec, .. } => Some(spec),
            #[cfg(target_os = "windows")]
            Self::Dx12 { spec, .. } => Some(spec),
            _ => None,
        }
    }

    pub(super) fn has_returned(&self, response: &Response) -> bool {
        self.external_spec().is_none_or(|spec| {
            matches!(response, Response::ImageRendered { spec: returned, .. } if spec == returned)
        })
    }

    pub(super) fn prepare_next_pages(&mut self) -> Option<usize> {
        match self {
            Self::Raster(pending) => pending.prepare_next_pages(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::Vulkan { .. } => None,
            #[cfg(target_os = "windows")]
            Self::Dx12 { .. } => None,
            #[cfg(target_os = "macos")]
            Self::Metal { .. } => None,
        }
    }

    pub(super) fn reply(
        &self,
        #[cfg(target_os = "macos")] transfer: &mut source_transfer::Sender,
        #[cfg(target_os = "linux")] descriptors: &descriptor_channel::Sender,
        #[cfg(target_os = "linux")] sequence: u64,
        #[cfg(target_os = "windows")] worker: &Child,
    ) -> Result<TargetReply, OpenFxHostError> {
        match self {
            Self::Raster(pending) => pending.reply(
                #[cfg(target_os = "macos")]
                transfer,
            ),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::Vulkan { storage, .. } => {
                // SAFETY: ProcessOwner holds this release through an exact
                // return or confirmed process exit, including an incomplete send.
                let (memory, semaphore) = unsafe { storage.export_handles() }
                    .map_err(|error| unavailable(error.to_string()))?;
                #[cfg(target_os = "linux")]
                descriptors.send_output(sequence, &[memory, semaphore])?;
                #[cfg(target_os = "windows")]
                let handles = source_handle::duplicate_output(
                    &[memory.as_handle(), semaphore.as_handle()],
                    worker,
                )?;
                Ok(TargetReply::OpenCl {
                    allocation_bytes: storage.allocation_bytes() as usize,
                    dedicated: storage.dedicated(),
                    #[cfg(target_os = "windows")]
                    handles,
                    admitted: None,
                })
            }
            #[cfg(target_os = "windows")]
            Self::Dx12 { storage, .. } => {
                let handles = source_handle::duplicate_output(&storage.handles(), worker)?;
                Ok(TargetReply::OpenCl {
                    allocation_bytes: storage.allocation_bytes() as usize,
                    dedicated: false,
                    handles,
                    admitted: None,
                })
            }
            #[cfg(target_os = "macos")]
            Self::Metal { surface, .. } => {
                Ok(TargetReply::MetalSurface { ticket: transfer.send_surface(surface)? })
            }
        }
    }

    pub(super) fn finish(
        self,
        spec: ImageSpec,
        height: u32,
        format: mondrian_effects::EffectValueFormat,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        probe: &mut impl ParentProbe,
    ) -> Result<OpenFxImageDelivery, OpenFxHostError> {
        match self {
            Self::Raster(pending) => pending
                .finish(spec, height, format, checkpoint, probe)
                .map(OpenFxImageDelivery::Raster),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::Vulkan { storage, .. } => {
                // The parent has checked has_returned before taking storage.
                checkpoint()?;
                Ok(OpenFxImageDelivery::Vulkan(OpenFxSettledVulkanImage {
                    layout: OpenFxImageLayout::from_spec(spec, height, format)?,
                    storage,
                }))
            }
            #[cfg(target_os = "windows")]
            Self::Dx12 { storage, .. } => {
                checkpoint()?;
                let bytes = storage.allocation_bytes() as usize;
                // SAFETY: ProcessOwner took backing only after the exact successful
                // ImageRendered response, which follows the worker's completed copy.
                let source = unsafe { storage.into_returned() };
                Ok(OpenFxImageDelivery::Dx12 {
                    layout: OpenFxImageLayout::from_spec(spec, height, format)?,
                    bytes,
                    source,
                })
            }
            #[cfg(target_os = "macos")]
            Self::Metal { spec: admitted, surface, request, bytes } => {
                if admitted != spec {
                    return Err(unavailable(
                        "settled Metal surface changed its admitted target",
                    ));
                }
                checkpoint()?;
                // The admitted request remains the sole device identity passed
                // to the renderer. Check it against the settled worker spec.
                let mondrian_effects::EffectGpuFrameDevice::Metal(device) = request.device();
                if device.get() != spec.metal_device_registry_id {
                    return Err(unavailable(
                        "settled Metal surface changed its device identity",
                    ));
                }
                Ok(OpenFxImageDelivery::Metal(OpenFxSettledMetalImage {
                    layout: OpenFxImageLayout::from_spec(spec, height, format)?,
                    surface,
                    request,
                    bytes,
                }))
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct PendingRaster {
    spec: ImageSpec,
    backing: std::sync::Arc<WritableAttachment>,
    uncommitted_retention: Option<super::image_scratch::OpenFxImageScratch>,
    reused: bool,
    pixels: Option<NativeOutputAllocation>,
}

impl Drop for PendingRaster {
    fn drop(&mut self) {
        if let Some(scratch) = self.uncommitted_retention.take() {
            scratch.abandon_output(&self.backing);
        }
    }
}

#[cfg(test)]
std::thread_local! { static REFUSE_TARGET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
/// One caller-thread fault seam; no process environment or production allocator changes.
#[cfg(test)]
pub(crate) struct TargetRefusalGuard(std::marker::PhantomData<std::rc::Rc<()>>);
#[cfg(test)]
impl Drop for TargetRefusalGuard {
    fn drop(&mut self) {
        REFUSE_TARGET.with(|value| value.set(false));
    }
}
#[cfg(test)]
pub(crate) fn refuse_next_full_image_target() -> TargetRefusalGuard {
    REFUSE_TARGET
        .with(|value| assert!(!value.replace(true), "one target fault per calling thread"));
    TargetRefusalGuard(std::marker::PhantomData)
}
impl PendingRaster {
    pub(super) fn prepare_next_pages(&mut self) -> Option<usize> {
        self.pixels.as_mut().and_then(NativeOutputAllocation::prepare_next_pages)
    }

    pub(super) fn acquire(
        spec: ImageSpec,
        backing: Option<std::sync::Arc<WritableAttachment>>,
        retain_as: Option<(super::image_scratch::OpenFxImageScratch, usize)>,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        spec.validate()?;
        let refusal = || {
            OpenFxHostError::HostResourceRefused(
                mondrian_effects::EffectProcessorHostResourceRefusal::OutputAllocation {
                    required_bytes: spec.required_bytes().unwrap_or(usize::MAX),
                },
            )
        };
        #[cfg(test)]
        if REFUSE_TARGET.with(|value| value.replace(false)) {
            return Err(refusal());
        }
        checkpoint()?;
        let reused = backing.is_some();
        let backing = match backing {
            Some(backing) => {
                if backing.logical_bytes() != spec.bytes {
                    return Err(invalid(
                        "reusable output backing differs from the requested raster",
                    ));
                }
                backing
            }
            None => {
                std::sync::Arc::new(WritableAttachment::acquire(spec.bytes).map_err(|_| refusal())?)
            }
        };
        let pixels =
            NativeOutputAllocation::acquire(spec.extent()?, checkpoint, reserve_native_output)?;
        checkpoint()?;
        let uncommitted_retention = retain_as.map(|(scratch, bytes)| {
            // A later Source callback must see this charge while the Output
            // loan pins the slot. It becomes reusable only after finish.
            scratch.install_output(std::sync::Arc::clone(&backing), bytes);
            scratch
        });
        Ok(Self {
            spec,
            backing,
            uncommitted_retention,
            reused,
            pixels: Some(pixels),
        })
    }
    pub(super) fn reply(
        &self,
        #[cfg(target_os = "macos")] transfer: &mut source_transfer::Sender,
    ) -> Result<TargetReply, OpenFxHostError> {
        self.backing.reply(
            #[cfg(target_os = "macos")]
            transfer,
        )
    }
    pub(super) fn finish(
        mut self,
        spec: ImageSpec,
        height: u32,
        format: mondrian_effects::EffectValueFormat,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        probe: &mut impl ParentProbe,
    ) -> Result<OpenFxProducedImage, OpenFxHostError> {
        if spec != self.spec {
            return Err(unavailable("complete image changed its admitted target"));
        }
        let origin = spec.origin(height)?;
        if self.reused {
            probe.event(ProbeEvent::OutputBackingReused);
        }
        let frame = materialize_native_output_profiled(
            self.backing.contents(),
            self.pixels.take().expect("one pending output allocation"),
            NativeOutputLayout {
                components: spec.components,
                depth: spec.depth,
                order: if spec.device_source_depth.is_some() {
                    NativeOutputOrder::BottomUp
                } else {
                    NativeOutputOrder::TopDown
                },
            },
            format,
            spec.sampling(),
            checkpoint,
            probe,
        )?;
        checkpoint()?;
        // The matching terminal preceded finish, and the bytes became an
        // independently owned and validated graph frame above.
        self.uncommitted_retention = None;
        Ok(OpenFxProducedImage { spec, format, image: Some((frame, origin)) })
    }
}
pub(super) fn empty(
    spec: ImageSpec,
    format: mondrian_effects::EffectValueFormat,
) -> Result<OpenFxProducedImage, OpenFxHostError> {
    spec.validate()?;
    if spec.bytes != 0 {
        return Err(unavailable("nonempty image has no admitted target"));
    }
    Ok(OpenFxProducedImage { spec, format, image: None })
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
struct ChildOpenClTarget {
    native: NativeOpenClOutput,
    // OpenCL borrows the Win32 handles. The native adapter duplicates the Linux
    // descriptors before importing, since OpenCL consumes the imported copies.
    _handles: writable_attachment::OpenClAttachment,
}

struct ChildTarget<'a> {
    shared: &'a pump::Shared,
    sampling: mondrian_core::ImageSampling,
    coverage: ImageCoverage,
    mapping: Option<memmap2::MmapMut>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    opencl: Option<ChildOpenClTarget>,
    #[cfg(target_os = "macos")]
    metal_file: Option<&'a mut Option<std::fs::File>>,
    #[cfg(target_os = "macos")]
    metal_surface: Option<metal_surface::Surface>,
    requested: Option<ImageSpec>,
    error: Option<OpenFxHostError>,
}
#[cfg(target_os = "macos")]
unsafe extern "C" fn metal_backing_fd(raw: *const c_void) -> c_int {
    use std::os::fd::AsRawFd;
    // SAFETY: the serialized provider borrows this stationary ChildTarget
    // throughout render_image. The native host only borrows the descriptor.
    unsafe { raw.cast::<ChildTarget<'_>>().as_ref() }
        .and_then(|target| target.metal_file.as_deref()?.as_ref())
        .map_or(-1, AsRawFd::as_raw_fd)
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn metal_target_surface(raw: *const c_void) -> *mut c_void {
    // SAFETY: render_image holds the stationary ChildTarget through native return.
    unsafe { raw.cast::<ChildTarget<'_>>().as_ref() }
        .and_then(|target| target.metal_surface.as_ref())
        .map_or(std::ptr::null_mut(), metal_surface::Surface::as_ptr)
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
unsafe extern "C" fn opencl_target(raw: *const c_void) -> *const NativeOpenClOutput {
    // SAFETY: the serialized callback borrows the stationary ChildTarget
    // through native return. Neither the result nor its handles may escape.
    unsafe { raw.cast::<ChildTarget<'_>>().as_ref() }
        .and_then(|target| target.opencl.as_ref())
        .map_or(std::ptr::null(), |output| {
            std::ptr::from_ref(&output.native)
        })
}

unsafe extern "C" fn acquire_target(
    raw: *const c_void,
    spec: *const NativeImageSpec,
    data: *mut *mut c_void,
    reusable_device_bytes: usize,
    bytes: *mut usize,
) -> c_int {
    if raw.is_null() || spec.is_null() || data.is_null() || bytes.is_null() {
        return -1;
    }
    // SAFETY: one serialized host callback, with a stationary stack context and
    // fixed borrowed POD/output cells. All unwind is caught before the C ABI.
    let target = unsafe { &mut *raw.cast_mut().cast::<ChildTarget<'_>>() };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> Result<c_int, OpenFxHostError> {
            if target.requested.is_some() {
                return Err(unavailable("duplicate complete-image target acquisition"));
            }
            let value = ImageSpec::from_native(unsafe { *spec }, target.sampling)?;
            target.coverage.validate_spec(value)?;
            if value.bytes == 0 {
                return Err(invalid("empty image requested target storage"));
            }
            target.requested = Some(value);
            let (reply, retain_device) =
                target.shared.request_output(value, reusable_device_bytes)?;
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            if let TargetReply::OpenCl { allocation_bytes, dedicated, admitted, .. } = reply {
                if target.shared.is_canceled() {
                    return Err(OpenFxHostError::Canceled);
                }
                let handles = admitted.ok_or_else(|| invalid("unadmitted OpenCL output loan"))?;
                let identity = value
                    .opencl_buffer_interop
                    .ok_or_else(|| invalid("OpenCL output was not requested"))?
                    .native();
                let [memory, semaphore] = handles.raw_handles();
                target.opencl = Some(ChildOpenClTarget {
                    native: NativeOpenClOutput {
                        identity,
                        memory,
                        semaphore,
                        allocation_bytes,
                        dedicated: u32::from(dedicated),
                    },
                    _handles: handles,
                });
                unsafe {
                    *data = std::ptr::null_mut();
                    *bytes = 0;
                }
                return Ok(1);
            }
            #[cfg(target_os = "macos")]
            if let TargetReply::MetalSurface { ticket } = reply {
                if value.metal_device_registry_id == 0 {
                    return Err(invalid("unexpected Metal surface for a non-surface output"));
                }
                let transfer = target
                    .shared
                    .source_transfer
                    .as_ref()
                    .ok_or_else(|| invalid("unbound Metal surface descriptor"))?;
                let surface = transfer.receive_surface(ticket)?;
                if target.shared.is_canceled() {
                    return Err(OpenFxHostError::Canceled);
                }
                // The native callback borrows this retained object through native return.
                target.metal_surface = Some(surface);
                unsafe {
                    *data = std::ptr::null_mut();
                    *bytes = 0;
                }
                return Ok(if retain_device { 2 } else { 1 });
            }
            let Some(file) = reply.claim(
                value.bytes,
                #[cfg(target_os = "macos")]
                target.shared.source_transfer.as_ref(),
            )?
            else {
                return Ok(0);
            };
            // SAFETY: authenticated parent-created backing, held at its exact size
            // through the matching terminal or verified retirement. Only this native
            // invocation writes; parent reads after this mapping has been dropped.
            let mut mapping =
                unsafe { memmap2::MmapOptions::new().len(value.bytes).map_mut(&file) }
                    .map_err(control_error)?;
            if target.shared.is_canceled() {
                return Err(OpenFxHostError::Canceled);
            }
            unsafe {
                *data = mapping.as_mut_ptr().cast();
                *bytes = mapping.len();
            }
            #[cfg(target_os = "macos")]
            if let Some(slot) = target.metal_file.as_deref_mut() {
                *slot = Some(file);
            }
            target.mapping = Some(mapping);
            Ok(if retain_device { 2 } else { 1 })
        },
    ));
    match outcome {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            target.error = Some(error);
            -1
        }
        Err(_) => {
            target.error = Some(unavailable("complete-image target callback panicked"));
            -1
        }
    }
}

impl NativeSession {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_image(
        &mut self,
        shared: &pump::Shared,
        input: &[u8],
        bytes: usize,
        info: &NativeFrameInfo,
        parameters: &[NativeParameter],
        diagnostic: Option<&mut child_diagnostic::NativeRenderDiagnostic>,
        sources: &[NativeSourceFrame],
        provider: Option<&NativeSourceProvider>,
        named: Option<&[NativeNamedInput]>,
        sampling: mondrian_core::ImageSampling,
        coverage: ImageCoverage,
        result: &mut Option<ImageSpec>,
    ) -> Result<mondrian_core::ColorFrameAlpha, NativeRenderError> {
        self.feedback = None;
        #[cfg(target_os = "macos")]
        let mut metal_file = None;
        let mut target = ChildTarget {
            shared,
            sampling,
            coverage,
            mapping: None,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            opencl: None,
            #[cfg(target_os = "macos")]
            metal_file: (self.backend == OpenFxRenderBackend::MetalBuffers)
                .then_some(&mut metal_file),
            #[cfg(target_os = "macos")]
            metal_surface: None,
            requested: None,
            error: None,
        };
        let callback = NativeTargetProvider {
            context: std::ptr::from_mut(&mut target).cast(),
            acquire: acquire_target,
            #[cfg(target_os = "macos")]
            backing_fd: Some(metal_backing_fd),
            #[cfg(not(target_os = "macos"))]
            backing_fd: None,
            #[cfg(target_os = "macos")]
            metal_surface: Some(metal_target_surface),
            #[cfg(not(target_os = "macos"))]
            metal_surface: None,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            opencl_output: Some(opencl_target),
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            opencl_output: None,
            requested_region: match &coverage {
                ImageCoverage::Full => std::ptr::null(),
                ImageCoverage::PixelBounds(region) => std::ptr::from_ref(region),
            },
        };
        let mut spec = NativeImageSpec::default();
        // SAFETY: exclusive same native handle; all input/query arenas and the
        // callback context/mapping outlive the call. Callback storage is retired
        // before a terminal response; no SDK address crosses the control channel.
        let status = unsafe {
            mondrian_openfx_session_render_image(
                self.handle.as_ptr(),
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                bytes,
                info,
                parameters.as_ptr(),
                parameters.len() as c_int,
                self.report.as_mut(),
                &shared.native_control(),
                diagnostic.map_or(std::ptr::null_mut(), std::ptr::from_mut),
                if sources.is_empty() {
                    std::ptr::null()
                } else {
                    sources.as_ptr()
                },
                sources.len(),
                provider.map_or(std::ptr::null(), std::ptr::from_ref),
                named.map_or(std::ptr::null(), |v| v.as_ptr()),
                named.map_or(0, <[NativeNamedInput]>::len),
                &callback,
                &mut spec,
            )
        };
        if target.error.is_some() {
            return Err(NativeRenderError::Rejected(6));
        }
        match self.finish_frame_action(status, 5, None) {
            Ok(alpha) => {
                let spec = ImageSpec::from_native(spec, sampling)
                    .map_err(|_| NativeRenderError::Rejected(6))?;
                coverage.validate_spec(spec).map_err(|_| NativeRenderError::Rejected(6))?;
                if spec.alpha() != alpha || target.requested != (!spec.is_empty()).then_some(spec) {
                    return Err(NativeRenderError::Rejected(6));
                }
                *result = Some(spec);
                Ok(alpha)
            }
            Err(NativeRenderError::PreflightBudgetRefused { required_bytes, feedback }) => {
                if !target.requested.is_some_and(|spec| {
                    required_bytes
                        == shared.refused_staging_bytes().unwrap_or(spec.raster_byte_len())
                }) {
                    return Err(NativeRenderError::Rejected(6));
                }
                Err(NativeRenderError::PreflightBudgetRefused { required_bytes, feedback })
            }
            other => other,
        }
    }
}

#[cfg(test)]
thread_local! {
    static GRAPH_IMAGE_PROBE: std::cell::Cell<Option<OpenFxRenderDiagnostic>> =
        const { std::cell::Cell::new(None) };
}

/// Instrument just the selected outer image call. Nested Source callbacks
/// execute with the slot empty and retain their original graph authority.
#[cfg(test)]
pub(crate) fn measure_graph_image<T>(render: impl FnOnce() -> T) -> (T, OpenFxRenderDiagnostic) {
    GRAPH_IMAGE_PROBE.with(|slot| {
        assert!(slot.replace(Some(OpenFxRenderDiagnostic::default())).is_none());
    });
    let output = std::panic::catch_unwind(std::panic::AssertUnwindSafe(render));
    let probe = GRAPH_IMAGE_PROBE.with(std::cell::Cell::take);
    let output = output.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    (output, probe.expect("scoped graph image report"))
}

impl OpenFxFilterSession {
    /// Resolve the selected full-CPU allocation layout on this same instance,
    /// without allocating a target or calling Output Render. Lawful prelude
    /// callbacks may still demand upstream images through the original service.
    pub fn query_image_layout(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<&EffectFloatFrame>,
        sampling: mondrian_core::ImageSampling,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<OpenFxImageLayout, OpenFxHostError> {
        let ranges: Option<&[OpenFxInputRange]> = self.input_layout.ports().map(|_| &[][..]);
        self.query_image_layout_with_owner(
            timing,
            parameters,
            input.map(EffectFloatImageInput::Viewport),
            sampling,
            ranges,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut source_input::ClosureOwner {
                observe: &mut |_| {
                    checkpoint()?;
                    Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                },
                memory: &mut |_| Ok(true),
            },
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn query_image_layout_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        ranges: Option<&[OpenFxInputRange]>,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<OpenFxImageLayout, OpenFxHostError> {
        match self.invoke_frame_owned(
            timing,
            parameters,
            FrameRequest::processor_image(
                input,
                mondrian_effects::EffectFrameExtent::new(self.width, self.height),
                self.input_format,
                sampling,
                ranges,
            ),
            owner_deadline,
            RenderObservation { owner, gui, probe: &mut () },
            FrameAction::ImageLayout,
            reserve_native_output,
        )? {
            FrameOutcome::ImageLayout(layout) => Ok(layout),
            _ => Err(unavailable(
                "image-layout query returned another frame result",
            )),
        }
    }

    /// Render the complete selected output support into parent-owned storage.
    ///
    /// This shares the instance, invocation serial and admission path with
    /// viewport processing. Empty support returns metadata without a raster.
    /// Named connected inputs use the compiler-owned service entry.
    pub fn produce_image(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<&EffectFloatFrame>,
        sampling: mondrian_core::ImageSampling,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<OpenFxProducedImage, OpenFxHostError> {
        self.produce_selected_image(timing, parameters, input, sampling, None, checkpoint)
    }

    /// Render the intersection of signed bottom-up pixel bounds with the
    /// actual RoD. The result retains the complete domain and carries only the
    /// published pixels. Ordered sessions publish complete images.
    pub fn produce_image_region(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<&EffectFloatFrame>,
        sampling: mondrian_core::ImageSampling,
        pixel_bounds: [i32; 4],
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<OpenFxProducedImage, OpenFxHostError> {
        self.produce_selected_image(
            timing,
            parameters,
            input,
            sampling,
            Some(pixel_bounds),
            checkpoint,
        )
    }

    fn produce_selected_image(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<&EffectFloatFrame>,
        sampling: mondrian_core::ImageSampling,
        region: Option<[i32; 4]>,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<OpenFxProducedImage, OpenFxHostError> {
        let ranges: Option<&[OpenFxInputRange]> = self.input_layout.ports().map(|_| &[][..]);
        self.produce_image_with_owner(
            timing,
            parameters,
            input.map(EffectFloatImageInput::Viewport),
            sampling,
            ranges,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            region,
            &mut source_input::ClosureOwner {
                observe: &mut |_| {
                    checkpoint()?;
                    Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                },
                memory: &mut |_| Ok(true),
            },
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn produce_image_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        ranges: Option<&[OpenFxInputRange]>,
        deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        region: Option<[i32; 4]>,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<OpenFxProducedImage, OpenFxHostError> {
        match self.produce_image_delivery_with_owner(
            timing, parameters, input, sampling, ranges, deadline, gui, region, None, owner,
        )? {
            OpenFxImageDelivery::Raster(image) => Ok(image),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            OpenFxImageDelivery::Vulkan(_) => {
                Err(unavailable("file output returned Vulkan storage"))
            }
            #[cfg(target_os = "windows")]
            OpenFxImageDelivery::Dx12 { .. } => {
                Err(unavailable("file output returned DX12 storage"))
            }
            #[cfg(target_os = "macos")]
            OpenFxImageDelivery::Metal(_) => {
                Err(unavailable("file output returned another storage type"))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn produce_image_delivery_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<EffectFloatImageInput<'_>>,
        sampling: mondrian_core::ImageSampling,
        ranges: Option<&[OpenFxInputRange]>,
        deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        region: Option<[i32; 4]>,
        frontier: Option<mondrian_effects::EffectGpuFrontierRequest>,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<OpenFxImageDelivery, OpenFxHostError> {
        #[cfg(target_os = "macos")]
        let target = match frontier {
            Some(request)
                if region.is_none()
                    && self.backend == OpenFxRenderBackend::MetalBuffers
                    && !gui.is_open()
                    && request.transfer().format().domain()
                        == mondrian_effects::EffectColorDomain::SceneLinearRgb =>
            {
                ImageTarget::PreferMetal(request)
            }
            _ => ImageTarget::Raster,
        };
        #[cfg(not(target_os = "macos"))]
        let target = {
            let _ = frontier;
            ImageTarget::Raster
        };
        let coverage = region.map_or(ImageCoverage::Full, ImageCoverage::PixelBounds);
        coverage.validate()?;
        if region.is_some() && matches!(self.render_mode, OpenFxRenderMode::Ordered(_)) {
            return Err(invalid(
                "ordered OpenFX output requires complete image publication",
            ));
        }
        let frame = FrameRequest::processor_image(
            input,
            mondrian_effects::EffectFrameExtent::new(self.width, self.height),
            self.input_format,
            sampling,
            ranges,
        );
        macro_rules! invoke {
            ($probe:expr) => {
                self.invoke_frame_owned(
                    timing,
                    parameters,
                    frame,
                    deadline,
                    RenderObservation { owner, gui, probe: $probe },
                    FrameAction::Image(coverage, target),
                    reserve_native_output,
                )
            };
        }
        #[cfg(test)]
        let result = if let Some(mut probe) = GRAPH_IMAGE_PROBE.with(std::cell::Cell::take) {
            assert!(
                probe.sequence.is_none(),
                "expected one native graph image action"
            );
            probe.owner = Some(self.owner);
            probe.worker_process_id = std::num::NonZeroU32::new(self.worker_process_id());
            let start = Instant::now();
            let result = invoke!(&mut probe);
            probe.owned_invocation_elapsed = Some(start.elapsed());
            probe.accepted_output = result.is_ok();
            GRAPH_IMAGE_PROBE.with(|slot| slot.set(Some(probe)));
            result
        } else {
            invoke!(&mut ())
        };
        #[cfg(not(test))]
        let result = invoke!(&mut ());
        match result? {
            FrameOutcome::Image(image) => Ok(image),
            _ => Err(unavailable(
                "complete-image invocation returned another frame purpose",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires owned GeneralProbe and same-source normal Product under bounded supervision"]
    fn full_image_budget_refusal_consumes_original_feedback_and_recovers_instance() {
        let case = "openfx_host::resident::output_image::tests::full_image_budget_refusal_consumes_original_feedback_and_recovers_instance";
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_QUALIFICATION_CHILD").unwrap(),
            case
        );
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_GENERAL_MODE").unwrap(),
            "domain-query"
        );
        std::fs::write(
            std::env::var_os("MONDRIAN_OPENFX_QUALIFICATION_ENTRY").unwrap(),
            case,
        )
        .unwrap();
        let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERAL_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
        let plugin = inspection
            .plugins
            .iter()
            .find(|p| p.identifier == "org.mondrian.fixture.general")
            .unwrap();
        let description =
            describe_openfx_selected(&helper, &inspection, plugin, OpenFxContext::General).unwrap();
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let mut session = OpenFxFilterSession::prepare_selected_with_layout(
            &helper,
            &inspection,
            plugin,
            4,
            3,
            format,
            mondrian_effects::EffectProjectGeometry::new(
                4,
                3,
                mondrian_core::SampleAspectRatio::SQUARE,
            )
            .unwrap(),
            OpenFxContext::General,
            OpenFxInputLayout::named(&description, vec![]).unwrap(),
            &mut || Ok(()),
        )
        .unwrap();
        let pid = session.worker_process_id();
        let timing = OpenFxRenderTiming {
            frame: 2.25,
            frame_rate: 24.,
            first_frame: 0.,
            last_frame: 8.,
        };
        let mut parameters = BTreeMap::from([(
            "Transition".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Double(0.25)),
        )]);
        let mut grants = Vec::new();
        let result = session.produce_image_with_owner(
            &timing,
            &parameters,
            None,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            Some(&[]),
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            None,
            &mut source_input::ClosureOwner {
                observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                memory: &mut |bytes| {
                    grants.push(bytes);
                    Ok(false)
                },
            },
        );
        let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) = result
        else {
            panic!("actual native target refusal lost its cause: {result:?}");
        };
        assert_eq!(grants, [required_bytes]);
        assert!(
            required_bytes > 2 * 12 * 6 * std::mem::size_of::<[f32; 4]>(),
            "grant includes both backing and returned Vec plus control metadata"
        );
        assert_eq!(session.sequence, 1);
        assert_eq!(session.last_invocation, 1);
        assert_eq!(feedback.snapshot.invocation(), 1);
        let native_owner = feedback.snapshot.native_owner();
        assert!(session.process.pending_output.is_none());
        assert!(
            session.take_feedback().is_none(),
            "refusal feedback has one returned authority"
        );
        grants.clear();
        let layout = session
            .query_image_layout_with_owner(
                &timing,
                &parameters,
                None,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                Some(&[]),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |bytes| {
                        grants.push(bytes);
                        Ok(false)
                    },
                },
            )
            .unwrap();
        assert!(
            grants.is_empty(),
            "layout resolves without output pixel-storage admission"
        );
        assert!(session.process.pending_output.is_none());
        let layout_feedback = session.take_feedback().unwrap();
        assert_eq!(layout_feedback.snapshot.native_owner(), native_owner);
        assert_eq!(
            layout_feedback.snapshot.invocation(),
            feedback.snapshot.invocation() + 1
        );
        let recovered = session
            .produce_image(
                &timing,
                &parameters,
                None,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(recovered.layout(), layout);
        assert!(
            recovered.image().unwrap().0.pixels().iter().all(|p| p[0] == 1.),
            "denial must not execute Render"
        );
        let recovered_feedback = session.take_feedback().unwrap();
        assert_eq!(recovered_feedback.snapshot.native_owner(), native_owner);
        assert_eq!(
            recovered_feedback.snapshot.invocation(),
            layout_feedback.snapshot.invocation() + 1
        );
        assert_eq!(session.worker_process_id(), pid);
        parameters.get_mut("Transition").unwrap().value = OpenFxParameterValue::Double(-0.25);
        grants.clear();
        let empty = session
            .produce_image_with_owner(
                &timing,
                &parameters,
                None,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                Some(&[]),
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                None,
                &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    },
                    memory: &mut |bytes| {
                        grants.push(bytes);
                        Ok(false)
                    },
                },
            )
            .unwrap();
        assert!(
            grants.is_empty(),
            "empty support must never ask for raster allocation"
        );
        assert!(empty.image().is_none());
        assert_eq!(
            session.take_feedback().unwrap().snapshot.native_owner(),
            native_owner
        );
        assert_eq!(
            session.last_invocation,
            recovered_feedback.snapshot.invocation() + 1
        );
        session.shutdown().unwrap();
    }

    #[test]
    #[ignore = "requires same-source normal Product and published Natron Misc.ofx"]
    fn regional_filter_transfers_only_demanded_current_source() {
        qualify_regional_filter(OpenFxRenderBackend::Cpu, None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires the normal Mondrian product and Blackmagic Gain 1.0 SDK sample"]
    fn metal_filter_uses_normal_worker_and_combined_output_budget() {
        qualify_regional_filter(OpenFxRenderBackend::MetalBuffers, None);
    }

    #[test]
    #[ignore = "requires the normal Mondrian product and Blackmagic Gain 1.0 with OpenCL"]
    fn opencl_filter_uses_normal_worker_and_combined_output_budget() {
        qualify_regional_filter(OpenFxRenderBackend::OpenClBuffers, None);
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    #[ignore = "requires GPUGain and the selected GPU's independently queried import information"]
    fn opencl_full_image_carries_the_worker_queue_import_identity() {
        let expected = std::env::var("MONDRIAN_OPENFX_OPENCL_BUFFER_IMPORT_IDENTITY").unwrap();
        let expected: OpenClBufferInterop = serde_json::from_str(&expected).unwrap();
        expected.validate().unwrap();
        qualify_regional_filter(OpenFxRenderBackend::OpenClBuffers, Some(expected));
    }

    #[test]
    #[ignore = "requires a same-source normal Product, DeviceDepthProbe and a native GPU"]
    fn native_device_half_preserves_viewport_and_regional_pixels() {
        use mondrian_effects::{
            EffectColorDomain, EffectFloatImage, EffectFrameExtent, EffectImageSupport,
            EffectProcessorQuestionState, EffectValueFormat, EffectWorkingPrecision,
        };

        let backend = match std::env::var("MONDRIAN_OPENFX_BACKEND").unwrap().as_str() {
            "opencl" => OpenFxRenderBackend::OpenClBuffers,
            "metal" => OpenFxRenderBackend::MetalBuffers,
            value => panic!("unknown device depth backend {value}"),
        };
        let (source_depth, output_depth) =
            match std::env::var("MONDRIAN_OPENFX_DEVICE_HALF_CASE").unwrap().as_str() {
                "half-float" => (NativePixelDepth::Half, NativePixelDepth::Float),
                "float-half" => (NativePixelDepth::Float, NativePixelDepth::Half),
                "half-half" => (NativePixelDepth::Half, NativePixelDepth::Half),
                value => panic!("unknown device depth case {value}"),
            };
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_DEVICE_HALF_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let plugin = inspection.unique_plugin("org.mondrian.fixture.device-depth").unwrap();
        let extent = if std::env::var_os("MONDRIAN_OPENFX_DEVICE_HALF_UHD").is_some() {
            EffectFrameExtent::new(3840, 2160)
        } else {
            EffectFrameExtent::new(5, 3)
        };
        let (width, height) = (extent.width(), extent.height());
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let mut input = Vec::new();
        let mut expected = Vec::new();
        for i in 0..(width * height) {
            let tiny = 2_f32.powi(-24) * (1.0 + (i % 3) as f32);
            let signed = -((i % 2047) as f32) * 0.25;
            input.push([signed, tiny, 2049.0, 0.5]);
            expected.push([signed, tiny, 2048.0, 0.5].map(f32::to_bits));
        }
        let frame = EffectFloatFrame::from_pixels(extent, format, sampling, input).unwrap();
        let region = [1, 0, 4, 2];
        let input = EffectFloatImage::from_frame(frame.clone(), [0, 0])
            .unwrap()
            .with_support(
                EffectImageSupport::new(
                    [0., 0., f64::from(width), f64::from(height)],
                    [0, 0, i64::from(width), i64::from(height)],
                    [0, i64::from(height)],
                )
                .unwrap(),
            )
            .unwrap();
        let mut session = OpenFxFilterSession::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &product,
                inspection: &inspection,
                plugin,
                width,
                height,
                input_format: format,
                project_geometry: EffectProjectGeometry::new(
                    width,
                    height,
                    mondrian_core::SampleAspectRatio::SQUARE,
                )
                .unwrap(),
                context: OpenFxContext::Filter,
                input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::Viewport,
                backend,
                crate::openfx_host::OpenFxOverlayMode::Disabled,
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let timing = OpenFxRenderTiming {
            frame: 1.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 12.0,
        };
        let gui = mondrian_effects::EffectProcessorGuiAdmission::CLOSED;
        let parameters = BTreeMap::new();
        let mut grants = Vec::new();
        let viewport = session
            .render_with_owner(
                &timing,
                &parameters,
                &frame,
                &[],
                None,
                gui,
                &mut source_input::ClosureOwner {
                    observe: &mut |_| Ok(EffectProcessorQuestionState::Unavailable),
                    memory: &mut |bytes| {
                        grants.push(bytes);
                        Ok(true)
                    },
                },
            )
            .unwrap();
        let compare = |actual: &EffectFloatFrame, expected: &[[u32; 4]]| {
            assert_eq!(actual.pixels().len(), expected.len());
            for (i, (pixel, want)) in actual.pixels().iter().zip(expected).enumerate() {
                assert_eq!(pixel.map(f32::to_bits), *want, "device pixel {i}");
            }
        };
        compare(&viewport, &expected);
        let source_bytes = expected.len() * source_depth.pixel_bytes(OpenFxClipComponent::Rgba);
        let output_bytes = expected.len() * output_depth.pixel_bytes(OpenFxClipComponent::Rgba);
        let staging = source_bytes.max(output_bytes);
        let device_bytes = staging
            + output_bytes
            + if backend == OpenFxRenderBackend::OpenClBuffers {
                source_bytes
            } else {
                0
            };
        let packed_source_bytes = if source_depth == NativePixelDepth::Half {
            expected_backing_extent(source_bytes)
        } else {
            0
        };
        assert_eq!(
            *grants.last().unwrap() - grants[0],
            device_bytes + packed_source_bytes,
            "viewport transient budget includes the actual device planes and Source repack",
        );
        let native_owner = session.take_feedback().unwrap().snapshot.native_owner();
        let pid = session.worker_process_id();
        struct DeviceOwner {
            retention_limit: usize,
            output_requests: Vec<(usize, usize)>,
            released: Vec<usize>,
        }
        impl source_input::RenderOwner for DeviceOwner {
            fn observe(
                &mut self,
                _: OpenFxRenderObservation<'_>,
            ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
                Ok(EffectProcessorQuestionState::Unavailable)
            }

            fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
                Ok(true)
            }

            fn reusable_backing_limit(&self) -> usize {
                self.retention_limit
            }

            fn release_device_backing(&mut self, bytes: usize) -> Result<(), OpenFxHostError> {
                self.released.push(bytes);
                Ok(())
            }

            fn acquire_image_output(
                &mut self,
                _: usize,
                required: usize,
            ) -> Result<bool, OpenFxHostError> {
                self.output_requests.push((required, 0));
                Ok(true)
            }

            fn acquire_reusable_image_output(
                &mut self,
                _: usize,
                required: usize,
                new_raster: usize,
                retained_device: usize,
            ) -> Result<source_input::ImageBackingAdmission, OpenFxHostError> {
                let backing = new_raster + retained_device;
                assert!(backing <= self.retention_limit);
                self.output_requests.push((required, backing));
                Ok(source_input::ImageBackingAdmission::Retained)
            }
        }
        let mut owner = DeviceOwner {
            retention_limit: device_bytes,
            output_requests: Vec::new(),
            released: Vec::new(),
        };
        let full_device_bytes = if backend == OpenFxRenderBackend::OpenClBuffers {
            device_bytes - staging
        } else {
            device_bytes
        };
        for requested in [None, None, Some(region)] {
            let image = session
                .produce_image_with_owner(
                    &timing,
                    &parameters,
                    Some(EffectFloatImageInput::Complete(input.view())),
                    sampling,
                    None,
                    None,
                    gui,
                    requested,
                    &mut owner,
                )
                .unwrap();
            let expected_device_bytes = if requested.is_some() {
                device_bytes
            } else {
                full_device_bytes
            };
            assert_eq!(
                session.retained_device_bytes(),
                expected_device_bytes.min(owner.retention_limit)
            );
            assert_eq!(image.spec.backend_bytes, expected_device_bytes);
            assert_eq!(image.spec.device_source_depth, Some(source_depth));
            assert_eq!(image.spec.depth, output_depth);
            let (samples, origin) = image.image().unwrap();
            let mut selected = Vec::new();
            for row in 0..samples.height() as usize {
                let start = (origin[1] as usize + row) * width as usize + origin[0] as usize;
                selected.extend_from_slice(&expected[start..start + samples.width() as usize]);
            }
            compare(samples, &selected);
            assert_eq!(
                session.take_feedback().unwrap().snapshot.native_owner(),
                native_owner
            );
        }
        let [(cold, retained), (warm, second_grant), _] = owner.output_requests.as_slice() else {
            panic!("each render must make one complete image request");
        };
        assert_eq!(*retained, full_device_bytes.min(owner.retention_limit));
        assert_eq!(*second_grant, 0);
        assert_eq!(*cold - *warm, *retained);
        let viewport = session
            .render_with_owner(&timing, &parameters, &frame, &[], None, gui, &mut owner)
            .unwrap();
        compare(&viewport, &expected);
        if full_device_bytes == device_bytes {
            assert_eq!(owner.released, [device_bytes]);
        } else {
            assert_eq!(owner.released, [full_device_bytes, device_bytes]);
        }
        assert_eq!(session.retained_device_bytes(), 0);
        session
            .produce_image_with_owner(
                &timing,
                &parameters,
                Some(EffectFloatImageInput::Complete(input.view())),
                sampling,
                None,
                None,
                gui,
                None,
                &mut owner,
            )
            .unwrap();
        assert_eq!(session.retained_device_bytes(), full_device_bytes);
        assert!(
            session.release_idle_device_backing(),
            "idle worker acknowledged device release"
        );
        assert_eq!(session.retained_device_bytes(), 0);
        assert_eq!(session.worker_process_id(), pid);
        session.shutdown().unwrap();
    }

    #[cfg(target_os = "macos")]
    fn metal_test_device() -> (wgpu::Device, wgpu::Queue, std::num::NonZeroU64) {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let registry_id = mondrian_renderer::context::metal_device_registry_id(&device).unwrap();
        (device, queue, registry_id)
    }

    #[cfg(target_os = "macos")]
    fn metal_test_handles(
        width: u32,
        height: u32,
    ) -> impl FnMut(ColorFrameAlpha) -> mondrian_renderer::GpuColorFrameHandle {
        use mondrian_renderer::color_frame::{
            ColorFrameDescriptor, ColorFrameDomain, ColorFrameEncoding, ColorFrameResidency,
            ColorFrameSpace, GpuColorFrameHandle, GpuColorFrameIdAllocator,
            GpuColorFrameTextureFormat,
        };
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        move |alpha| {
            GpuColorFrameHandle::new(
                ids.allocate().unwrap(),
                ColorFrameDescriptor {
                    width,
                    height,
                    alpha,
                    color_space: ColorFrameSpace::Working(
                        mondrian_core::WorkingColorSpace::LinearRec709,
                    ),
                    domain: ColorFrameDomain::Effect,
                    encoding: ColorFrameEncoding::LinearFloat,
                    residency: ColorFrameResidency::Gpu,
                },
                GpuColorFrameTextureFormat::Rgba32Float,
                "OpenFX Metal validation",
            )
            .unwrap()
        }
    }

    #[cfg(target_os = "macos")]
    fn download_metal_frame(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &mondrian_renderer::GpuColorFrameResource<
            mondrian_renderer::GpuColorFrameWgpuResource,
        >,
    ) -> Vec<f32> {
        use mondrian_renderer::color_frame::{GpuColorFrameReadback, GpuColorFrameReadbackPlan};

        let plan = GpuColorFrameReadbackPlan::encoded_rgba32float(frame.handle().clone()).unwrap();
        let mut encoder = device.create_command_encoder(&Default::default());
        let buffer =
            GpuColorFrameReadback::record_copy(device, &mut encoder, &plan, frame).unwrap();
        let submission = queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (send, receive) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| send.send(res).unwrap());
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(6)),
            })
            .unwrap();
        receive.try_recv().unwrap().unwrap();
        let output = plan.unpack_mapped_rgba32float(&slice.get_mapped_range().unwrap()).unwrap();
        buffer.unmap();
        output
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a normal Mondrian worker, Metal hardware and Blackmagic Gain"]
    fn native_metal_surface_grant_settles_without_reusing_published_storage() {
        use mondrian_effects::{
            EffectColorDomain, EffectFloatImage, EffectFrameExtent, EffectImageSupport,
            EffectProcessorGuiAdmission, EffectProcessorQuestionState, EffectWorkingPrecision,
        };

        #[derive(Default)]
        struct Admission {
            bytes: Option<(usize, usize)>,
            limit: Option<usize>,
            cancel_at_output: bool,
        }
        impl source_input::RenderOwner for Admission {
            fn observe(
                &mut self,
                _: OpenFxRenderObservation<'_>,
            ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
                if self.cancel_at_output && self.bytes.is_some() {
                    return Err(OpenFxHostError::Canceled);
                }
                Ok(EffectProcessorQuestionState::Unavailable)
            }
            fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
                Ok(true)
            }
            fn acquire_image_output(
                &mut self,
                pixels: usize,
                required: usize,
            ) -> Result<bool, OpenFxHostError> {
                assert!(self.bytes.replace((pixels, required)).is_none());
                Ok(self.limit.is_none_or(|limit| required <= limit))
            }
            fn resolves_input(&self) -> bool {
                true
            }
        }

        let (device, queue, registry_id) = metal_test_device();

        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_METAL_GAIN_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let plugin = inspection.unique_plugin("com.OpenFXSample.Gain").unwrap();
        let (width, height) = (7, 5);
        let extent = EffectFrameExtent::new(width, height);
        let geometry =
            EffectProjectGeometry::new(width, height, mondrian_core::SampleAspectRatio::SQUARE)
                .unwrap();
        let kind = crate::openfx_effect::register_selected_openfx_filter(
            &product,
            &inspection,
            "com.OpenFXSample.Gain",
        )
        .unwrap();
        let effect =
            mondrian_effects::instantiate_effect_node_with_project_geometry(kind, geometry)
                .unwrap();
        let context = mondrian_effects::EffectFrameContext::new(
            mondrian_core::Rational::FPS_24,
            geometry,
            mondrian_core::TimelineTimeRange::new(
                mondrian_core::TimelineTime::ZERO,
                mondrian_core::TimelineTime::ONE,
            )
            .unwrap(),
        )
        .unwrap();
        let graph =
            mondrian_effects::PreparedEffectProgram::prepare_hierarchical_with_frame_context(
                &[effect],
                &[],
                &[],
                &[],
                mondrian_core::WorkingColorSpace::LinearRec709,
                context,
                &mondrian_effects::LutPreparationCache::uncached(),
            )
            .unwrap()
            .evaluate(mondrian_core::TimelineTime::ZERO)
            .unwrap();
        let [gain_stage] = graph.stage_bindings() else {
            panic!("single authored Gain stage")
        };
        let node = gain_stage.output_value();
        let gpu =
            mondrian_renderer::HeterogeneousGpuExecutionCapability::scene_linear_f32().unwrap();
        let prepare = |extent| {
            mondrian_effects::PreparedHeterogeneousEffectWork::prepare(
                graph.clone(),
                gpu.environment(),
                gpu.request(
                    extent,
                    mondrian_effects::EffectGraphExecutionBudget::new(
                        1 << 20,
                        1 << 20,
                        1 << 20,
                        64,
                        192,
                    ),
                ),
            )
            .unwrap()
        };
        let exact_work = prepare(extent);
        let target = exact_work
            .gpu_frontier_request(
                node,
                mondrian_effects::EffectGpuFrameDevice::Metal(registry_id),
            )
            .unwrap();
        let other_device =
            std::num::NonZeroU64::new(if registry_id.get() == 1 { 2 } else { 1 }).unwrap();
        let wrong_device = exact_work
            .gpu_frontier_request(
                node,
                mondrian_effects::EffectGpuFrameDevice::Metal(other_device),
            )
            .unwrap();
        let different_extent = prepare(EffectFrameExtent::new(width + 1, height));
        let wrong_raster = different_extent
            .gpu_frontier_request(
                node,
                mondrian_effects::EffectGpuFrameDevice::Metal(registry_id),
            )
            .unwrap();

        let format = mondrian_effects::EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightFloat,
        );
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let pixels = (0..width * height)
            .map(|i| {
                [
                    i as f32 * 0.125 - 4.0,
                    (i / width) as f32 * 0.25,
                    2.0,
                    0.625,
                ]
            })
            .collect::<Vec<_>>();
        let input = EffectFloatImage::from_frame(
            EffectFloatFrame::from_pixels(extent, format, sampling, pixels.clone()).unwrap(),
            [0, 0],
        )
        .unwrap()
        .with_support(
            EffectImageSupport::new(
                [0.0, 0.0, f64::from(width), f64::from(height)],
                [0, 0, i64::from(width), i64::from(height)],
                [0, i64::from(height)],
            )
            .unwrap(),
        )
        .unwrap();
        let mut session = OpenFxFilterSession::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &product,
                inspection: &inspection,
                plugin,
                width,
                height,
                input_format: format,
                project_geometry: geometry,
                context: OpenFxContext::Filter,
                input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::Viewport,
                OpenFxRenderBackend::MetalBuffers,
                crate::openfx_host::OpenFxOverlayMode::Disabled,
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let timing = OpenFxRenderTiming {
            frame: 1.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 12.0,
        };
        let parameters = |gain| {
            BTreeMap::from([(
                "scale".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(gain)),
            )])
        };
        let mut file_admission = Admission::default();
        let file = session
            .produce_image_with_owner(
                &timing,
                &parameters(0.5),
                Some(EffectFloatImageInput::Complete(input.view())),
                sampling,
                None,
                None,
                EffectProcessorGuiAdmission::CLOSED,
                None,
                &mut file_admission,
            )
            .unwrap();
        let (logical_bytes, file_required) = file_admission.bytes.unwrap();
        assert_eq!(logical_bytes, file.layout().pixel_bytes());
        let (file_pixels, _) = file.into_image().unwrap();

        let allocation = metal_surface::Layout::plan(extent).unwrap().allocation_bytes();
        let required =
            file_required - output_backing_charge(logical_bytes).unwrap() - logical_bytes
                + allocation;
        let render =
            |session: &mut OpenFxFilterSession, gain, target, admission: &mut Admission| {
                session.produce_image_delivery_with_owner(
                    &timing,
                    &parameters(gain),
                    Some(EffectFloatImageInput::Complete(input.view())),
                    sampling,
                    None,
                    None,
                    EffectProcessorGuiAdmission::CLOSED,
                    None,
                    Some(target),
                    admission,
                )
            };

        let pid = session.worker_process_id();
        let insufficient_native_bytes = target.with_max_retained_bytes(allocation - 1);
        for mismatch in [wrong_device, wrong_raster, insufficient_native_bytes] {
            let mut owner = Admission::default();
            let before = session.last_invocation;
            let OpenFxImageDelivery::Raster(image) =
                render(&mut session, 0.5, mismatch, &mut owner).unwrap()
            else {
                panic!("ineligible surface did not use the file target")
            };
            assert_eq!(owner.bytes, Some((logical_bytes, file_required)));
            assert_eq!(session.last_invocation, before + 1);
            assert_eq!(session.worker_process_id(), pid);
            let (frame, origin) = image.into_image().unwrap();
            assert_eq!(origin, [0, 0]);
            assert_eq!(frame.pixels(), file_pixels.pixels());
        }

        let mut denied = Admission { limit: Some(required - 1), ..Default::default() };
        assert!(matches!(
            render(&mut session, 0.5, target, &mut denied),
            Err(OpenFxHostError::PreflightBudgetRefused { .. }),
        ));
        assert_eq!(denied.bytes, Some((allocation, required)));
        assert!(session.process.pending_output.is_none());
        assert_eq!(session.worker_process_id(), pid);

        let mut admitted = Admission { limit: Some(required), ..Default::default() };
        let OpenFxImageDelivery::Metal(first) =
            render(&mut session, 0.5, target, &mut admitted).unwrap()
        else {
            panic!("eligible Gain result did not use IOSurface")
        };
        assert_eq!(admitted.bytes, Some((allocation, required)));
        assert_eq!(
            first.request().device(),
            mondrian_effects::EffectGpuFrameDevice::Metal(registry_id)
        );
        assert_eq!(first.layout.raster(), Some((extent, [0, 0])));
        let OpenFxImageDelivery::Metal(second) =
            render(&mut session, 0.25, target, &mut Admission::default()).unwrap()
        else {
            panic!("eligible Gain result did not use IOSurface")
        };
        assert_eq!(session.worker_process_id(), pid);

        let mut canceled = Admission { cancel_at_output: true, ..Default::default() };
        assert!(matches!(
            render(&mut session, 0.75, target, &mut canceled),
            Err(OpenFxHostError::Canceled)
        ));
        assert_eq!(canceled.bytes, Some((allocation, required)));
        assert!(session.process.pending_output.is_none());
        drop(session);

        use mondrian_renderer::color_frame::GpuColorFrameResourceTable;
        use mondrian_renderer::metal_shared_frame::MetalSharedFrameAdmission;

        let mut admission = MetalSharedFrameAdmission::new(&device, &queue).unwrap();
        let mut table = GpuColorFrameResourceTable::new();
        let mut handle = metal_test_handles(width, height);
        let deadline = || Instant::now() + Duration::from_secs(6);
        for (image, gain) in [(first, 0.5), (second, 0.25)] {
            let native_alpha = image.layout.format().alpha();
            assert_eq!(image.request(), target);
            let target_alpha = image.request().transfer().format().alpha();
            let handle = handle(target_alpha);
            let grant = MetalSharedFrameAdmission::required_bytes(&handle).unwrap();
            let layout = mondrian_effects::EffectFloatImageLayout::new(
                image.layout.raster(),
                image.layout.format(),
                image.layout.domain().sampling(),
            )
            .unwrap();
            let frame = mondrian_effects::EffectGpuFrontierFrame::new(
                image.request(),
                layout,
                image.retained_bytes(),
                image.into_renderer_source(),
            );
            let published = admission
                .admit_frontier(frame, handle.clone(), grant, deadline(), || false)
                .unwrap();
            table.insert(published).unwrap();
            let output = download_metal_frame(&device, &queue, table.get(&handle).unwrap());
            for (actual, original) in output.chunks_exact(4).zip(&pixels) {
                let expected = [
                    gain * original[0],
                    gain * original[1],
                    gain * original[2],
                    original[3],
                ];
                let expected =
                    mondrian_effects::convert_alpha_sample(expected, native_alpha, target_alpha)
                        .unwrap();
                assert_eq!(
                    bytemuck::cast_slice::<f32, u8>(actual),
                    bytemuck::bytes_of(&expected)
                );
            }
        }

        let mut bank = mondrian_effects::EffectExecutionSession::new(
            mondrian_effects::EffectExecutionSessionConfig::default(),
        );
        let mut control = mondrian_effects::EffectProcessorControl::uncancelled();
        let gpu_frontier =
            |bank: &mut mondrian_effects::EffectExecutionSession,
             target,
             control: &mut mondrian_effects::EffectProcessorControl<'_>| {
                bank.produce_processor_gpu_frontier_f32(
                    &graph,
                    target,
                    EffectFloatImageInput::Complete(input.view()),
                    format,
                    sampling,
                    0,
                    control,
                )
                .unwrap()
            };
        let device_frame = gpu_frontier(&mut bank, target, &mut control);
        let mondrian_effects::EffectGpuFrontierOutput::Device(device_frame) = device_frame else {
            panic!("the retained Effects processor did not deliver its eligible native frame")
        };
        assert_eq!(device_frame.request(), target);
        assert_eq!(device_frame.retained_bytes(), allocation);
        let device_feedback = control.take_feedback().unwrap();
        assert_eq!(device_feedback.len(), 1);
        let device_reply = device_feedback.iter().next().unwrap();
        assert_eq!(
            device_reply.frame_output,
            mondrian_effects::EffectProcessorFrameOutput::PendingDevice
        );
        let fallback = gpu_frontier(&mut bank, wrong_device, &mut control);
        let mondrian_effects::EffectGpuFrontierOutput::Cpu(
            mondrian_effects::EffectFloatImageOutput::Complete(fallback),
        ) = fallback
        else {
            panic!("the retained Effects processor did not deliver its original file output")
        };
        let fallback_feedback = control.take_feedback().unwrap();
        assert_eq!(fallback_feedback.len(), 1);
        let fallback_reply = fallback_feedback.iter().next().unwrap();
        assert_eq!(device_reply.feedback.owner, fallback_reply.feedback.owner);
        assert_eq!(
            device_reply.feedback.snapshot.invocation() + 1,
            fallback_reply.feedback.snapshot.invocation()
        );
        let expected = fallback.image().unwrap().0;
        let native_alpha = device_frame.layout().format().alpha();
        let target_alpha = target.transfer().format().alpha();
        let bank_handle = handle(target_alpha);
        let grant = MetalSharedFrameAdmission::required_bytes(&bank_handle).unwrap();
        let output = admission
            .admit_frontier(device_frame, bank_handle, grant, deadline(), || false)
            .unwrap();
        for (actual, original) in download_metal_frame(&device, &queue, &output)
            .chunks_exact(4)
            .zip(expected.pixels())
        {
            let expected =
                mondrian_effects::convert_alpha_sample(*original, native_alpha, target_alpha)
                    .unwrap();
            assert_eq!(
                bytemuck::cast_slice::<f32, u8>(actual),
                bytemuck::bytes_of(&expected)
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a Metal wgpu device with IOSurface support"]
    fn metal_surface_admission_validates_grant_cancellation_and_float_alpha() {
        use mondrian_effects::EffectAlphaMaterializationAdmission::{
            FiniteStraightCoverage, Preserve,
        };
        use mondrian_renderer::metal_shared_frame::{
            MetalSharedFrameAdmission, MetalSharedFrameError,
        };

        let (device, queue, registry_id) = metal_test_device();
        let (width, height) = (7, 5);
        let extent = mondrian_effects::EffectFrameExtent::new(width, height);
        let mut admission = MetalSharedFrameAdmission::new(&device, &queue).unwrap();
        let mut handle = metal_test_handles(width, height);
        let deadline = || Instant::now() + Duration::from_secs(6);
        let download = |frame: &_| download_metal_frame(&device, &queue, frame);

        // Supply pixels that a conforming plugin would never deliver.
        unsafe extern "C" {
            fn IOSurfaceLock(surface: *mut c_void, options: u32, seed: *mut u32) -> c_int;
            fn IOSurfaceUnlock(surface: *mut c_void, options: u32, seed: *mut u32) -> c_int;
            fn IOSurfaceGetBaseAddress(surface: *mut c_void) -> *mut u8;
            fn IOSurfaceGetBytesPerRow(surface: *mut c_void) -> usize;
        }
        let synthetic = |replacement: [f32; 4]| {
            let surface = metal_surface::Layout::plan(extent).unwrap().acquire().unwrap();
            // SAFETY: the fresh exclusive surface owns all these padded rows.
            unsafe {
                let pointer = surface.as_ptr();
                assert_eq!(IOSurfaceLock(pointer, 0, std::ptr::null_mut()), 0);
                let base = IOSurfaceGetBaseAddress(pointer);
                let stride = IOSurfaceGetBytesPerRow(pointer);
                assert!(!base.is_null() && stride >= width as usize * 16);
                for y in 0..height as usize {
                    for x in 0..width as usize {
                        let pixel = if x == 1 && y == 2 {
                            replacement
                        } else {
                            [-0.0, 1.0, 2.0, 0.5]
                        };
                        base.add(y * stride + x * 16).cast::<[f32; 4]>().write_unaligned(pixel);
                    }
                }
                assert_eq!(IOSurfaceUnlock(pointer, 0, std::ptr::null_mut()), 0);
            }
            surface
        };
        let grant =
            MetalSharedFrameAdmission::required_bytes(&handle(ColorFrameAlpha::StraightFloat))
                .unwrap();
        let mut attempt =
            |surface: &metal_surface::Surface, alpha, transfer, available: u64, canceled| {
                let target = if transfer == Preserve {
                    alpha
                } else {
                    ColorFrameAlpha::StraightCoverage
                };
                let source = std::ptr::NonNull::new(surface.as_ptr()).unwrap();
                // SAFETY: the test initialized every pixel and released its mutable lock.
                unsafe {
                    admission.admit(
                        source,
                        registry_id,
                        handle(target),
                        (alpha, transfer),
                        available,
                        deadline(),
                        || canceled,
                    )
                }
            };
        let corrupted = synthetic([f32::NAN, 1.0, 2.0, 0.5]);
        assert!(matches!(
            attempt(
                &corrupted,
                ColorFrameAlpha::StraightFloat,
                Preserve,
                grant - 1,
                false
            ),
            Err(MetalSharedFrameError::GrantExceeded { .. })
        ));
        assert!(matches!(
            attempt(
                &corrupted,
                ColorFrameAlpha::StraightFloat,
                Preserve,
                grant,
                true
            ),
            Err(MetalSharedFrameError::Canceled)
        ));
        assert!(matches!(
            attempt(
                &corrupted,
                ColorFrameAlpha::StraightFloat,
                Preserve,
                grant,
                false
            ),
            Err(MetalSharedFrameError::InvalidSamples)
        ));
        let signed = synthetic([-0.0, 1.0, 2.0, -0.25]);
        assert!(matches!(
            attempt(
                &signed,
                ColorFrameAlpha::StraightCoverage,
                Preserve,
                grant,
                false
            ),
            Err(MetalSharedFrameError::InvalidSamples)
        ));
        let float = attempt(
            &signed,
            ColorFrameAlpha::StraightFloat,
            Preserve,
            grant,
            false,
        )
        .unwrap();
        assert_eq!(
            download(&float)[((height - 1 - 2) * width + 1) as usize * 4 + 3],
            -0.25
        );
        let opaque = synthetic([-0.0, 1.0, 2.0, f32::NAN]);
        let opaque = attempt(&opaque, ColorFrameAlpha::Opaque, Preserve, grant, false).unwrap();
        assert!(download(&opaque)
            .chunks_exact(4)
            .all(|pixel| pixel[3].to_bits() == 1.0f32.to_bits()));
        // Compare the native transfer against the same CPU numeric primitive
        // used by PreparedHeterogeneousEffectWork. Include subnormal lanes,
        // tiny denominators, powers of two and ordinary fractional division.
        for sample in [
            [-0.0, 0.0, -0.0, -0.0],
            [f32::from_bits(1), -f32::from_bits(3), 0.25, 0.75],
            [f32::MIN_POSITIVE, -1.0, 33.0, 0.3],
            [
                f32::from_bits(1),
                -f32::from_bits(456),
                f32::MIN_POSITIVE,
                f32::from_bits(9),
            ],
            [f32::MAX * 0.25, -0.25, 0.125, 0.5],
            [f32::MAX, f32::MIN, -0.0, 1.0],
        ] {
            let surface = synthetic(sample);
            let frame = attempt(
                &surface,
                ColorFrameAlpha::PremultipliedFloat,
                FiniteStraightCoverage,
                grant,
                false,
            )
            .unwrap();
            let output = download(&frame);
            let offset = ((height - 1 - 2) * width + 1) as usize * 4;
            let cpu = mondrian_effects::convert_alpha_sample(
                sample,
                ColorFrameAlpha::PremultipliedFloat,
                ColorFrameAlpha::StraightCoverage,
            )
            .unwrap();
            assert_eq!(
                bytemuck::cast_slice::<f32, u8>(&output[offset..offset + 4]),
                bytemuck::bytes_of(&cpu),
                "CPU and GPU transfer of {sample:?}",
            );
        }
        for sample in [
            [f32::MAX, 0.0, 0.0, 0.5],
            [f32::from_bits(1), 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.25],
        ] {
            let surface = synthetic(sample);
            assert!(
                matches!(
                    attempt(
                        &surface,
                        ColorFrameAlpha::PremultipliedFloat,
                        FiniteStraightCoverage,
                        grant,
                        false
                    ),
                    Err(MetalSharedFrameError::InvalidSamples)
                ),
                "invalid CPU frontier sample {sample:?} admitted by GPU"
            );
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn assert_vulkan_gain(
        gpu: &mondrian_renderer::GpuContext,
        image: OpenFxSettledVulkanImage,
        source: &EffectFloatFrame,
    ) {
        use mondrian_renderer::{
            vulkan_shared_frame::VulkanSharedFrameAdmission, ColorFrameDescriptor,
            ColorFrameDomain, ColorFrameEncoding, ColorFrameResidency, ColorFrameSpace,
            GpuColorFrameHandle, GpuColorFrameIdAllocator, GpuColorFrameReadback,
            GpuColorFrameReadbackPlan, GpuColorFrameTextureFormat,
        };
        let mut ids = GpuColorFrameIdAllocator::new(1).unwrap();
        let handle = GpuColorFrameHandle::new(
            ids.allocate().unwrap(),
            ColorFrameDescriptor {
                width: source.width(),
                height: source.height(),
                color_space: ColorFrameSpace::Working(
                    mondrian_core::WorkingColorSpace::LinearRec709,
                ),
                domain: ColorFrameDomain::Effect,
                encoding: ColorFrameEncoding::LinearFloat,
                residency: ColorFrameResidency::Gpu,
                alpha: image.layout.format().alpha(),
            },
            GpuColorFrameTextureFormat::Rgba32Float,
            "OpenFX admitted Vulkan output",
        )
        .unwrap();
        let mut admission = VulkanSharedFrameAdmission::new(&gpu.device, &gpu.queue).unwrap();
        let timeout = Duration::from_secs(10);
        let output = admission
            .admit(
                image.into_renderer_source(),
                handle.clone(),
                (
                    handle.descriptor().alpha,
                    mondrian_effects::EffectAlphaMaterializationAdmission::Preserve,
                ),
                VulkanSharedFrameAdmission::required_bytes(&handle).unwrap(),
                Instant::now() + timeout,
                || false,
            )
            .unwrap();

        // The renderer publishes after its status word. Full readback below
        // belongs to the qualification only.
        let plan = GpuColorFrameReadbackPlan::encoded_rgba32float(handle).unwrap();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let readback =
            GpuColorFrameReadback::record_copy(&gpu.device, &mut encoder, &plan, &output).unwrap();
        let slice = readback.slice(..);
        let (send, receive) = std::sync::mpsc::channel();
        let submission = gpu.queue.submit([encoder.finish()]);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            send.send(result).unwrap()
        });
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(timeout),
            })
            .unwrap();
        receive.recv_timeout(timeout).unwrap().unwrap();
        let values = plan.unpack_mapped_rgba32float(&slice.get_mapped_range().unwrap()).unwrap();
        readback.unmap();
        assert_eq!(values.len(), source.pixels().len() * 4);
        for (sample, &[r, g, b, a]) in values.chunks_exact(4).zip(source.pixels()) {
            assert_eq!(
                <[f32; 4]>::try_from(sample).unwrap().map(f32::to_bits),
                [0.5 * r, 0.5 * g, 0.5 * b, a].map(f32::to_bits),
            );
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    struct ExternalOutputLoanProbe<F> {
        on_publish: Option<F>,
        cancellation_sent: bool,
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    impl<F: FnOnce()> ParentProbe for ExternalOutputLoanProbe<F> {
        type Stamp = ();

        fn start(&mut self) {}
        fn measure_child(&self) -> bool {
            false
        }
        fn record_child(&mut self, _: child_diagnostic::OpenFxChildRenderDiagnostic) {}
        fn finish(&mut self, _: OpenFxRenderPhase, _: ()) {}
        fn slept(&mut self, _: Duration, _: ()) {}
        fn prepared_output_pages(&mut self, _: usize, _: ()) {}
        fn output_admission_checkpoint(
            &mut self,
            checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
        ) -> Result<(), OpenFxHostError> {
            checkpoint()
        }

        fn event(&mut self, event: ProbeEvent) {
            match event {
                ProbeEvent::ExternalOutputReplyCommitted => {
                    self.on_publish.take().expect("one external OpenCL output loan")();
                }
                ProbeEvent::CancelCommitted => self.cancellation_sent = true,
                _ => {}
            }
        }
    }

    fn qualify_regional_filter(
        backend: OpenFxRenderBackend,
        expected_opencl: Option<OpenClBufferInterop>,
    ) {
        use mondrian_effects::{
            EffectColorDomain, EffectFloatImage, EffectFrameExtent, EffectImageSupport,
            EffectProcessorQuestionState, EffectValueFormat, EffectWorkingPrecision,
        };

        enum Admission {
            Memory(usize),
            Output(usize, usize),
        }
        #[derive(Default)]
        struct Owner<'a> {
            admissions: Vec<Admission>,
            deny_device_buffers: bool,
            deny_image_output: bool,
            canceled: Option<&'a std::cell::Cell<bool>>,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            opencl_offer: Option<OpenClOutputOffer>,
        }
        impl source_input::RenderOwner for Owner<'_> {
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            fn opencl_output(&self) -> Option<OpenClOutputOffer> {
                self.opencl_offer.clone()
            }

            fn observe(
                &mut self,
                observation: OpenFxRenderObservation<'_>,
            ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
                if matches!(observation, OpenFxRenderObservation::Checkpoint)
                    && self.canceled.is_some_and(std::cell::Cell::get)
                {
                    return Err(OpenFxHostError::Canceled);
                }
                Ok(EffectProcessorQuestionState::Unavailable)
            }
            fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
                self.admissions.push(Admission::Memory(bytes));
                Ok(!self.deny_device_buffers || self.admissions.len() == 1)
            }
            fn acquire_image_output(
                &mut self,
                pixels: usize,
                required: usize,
            ) -> Result<bool, OpenFxHostError> {
                self.admissions.push(Admission::Output(pixels, required));
                Ok(!self.deny_image_output)
            }
            fn resolves_input(&self) -> bool {
                true
            }
            fn resolve_input(
                &mut self,
                _: source_input::InputRequest,
            ) -> Result<source_input::ResolvedInput, OpenFxHostError> {
                panic!("current pixels already belong to the entering graph value")
            }
        }
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let buffers = backend.staging_buffers();
        let device = buffers != 0;
        let (path, identifier) = match backend {
            OpenFxRenderBackend::Cpu => ("MONDRIAN_OPENFX_INVERT_BINARY", "net.sf.openfx.Invert"),
            OpenFxRenderBackend::MetalBuffers => {
                ("MONDRIAN_OPENFX_METAL_GAIN_BINARY", "com.OpenFXSample.Gain")
            }
            OpenFxRenderBackend::OpenClBuffers if expected_opencl.is_some() => (
                "MONDRIAN_OPENFX_SUPPORT_GPU_GAIN_BINARY",
                "com.OpenFXSample.GPUGain",
            ),
            OpenFxRenderBackend::OpenClBuffers => (
                "MONDRIAN_OPENFX_OPENCL_GAIN_BINARY",
                "com.OpenFXSample.Gain",
            ),
        };
        let binary = PathBuf::from(std::env::var_os(path).expect("native filter fixture"));
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let plugin = inspection
            .plugins
            .iter()
            .find(|plugin| plugin.identifier == identifier)
            .unwrap();
        let (width, height) = match backend {
            OpenFxRenderBackend::Cpu => (192, 108),
            OpenFxRenderBackend::MetalBuffers => (2880, 1620),
            OpenFxRenderBackend::OpenClBuffers => (1920, 1536),
        };
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let input = EffectFloatImage::from_frame(
            EffectFloatFrame::from_pixels(
                EffectFrameExtent::new(width, height),
                format,
                sampling,
                (0..width * height)
                    .map(|i| [(i % 7) as f32 / 8., (i % 13) as f32 / 16., 0.75, 0.25])
                    .collect(),
            )
            .unwrap(),
            [0, 0],
        )
        .unwrap()
        .with_support(
            EffectImageSupport::new(
                [0., 0., f64::from(width), f64::from(height)],
                [0, 0, i64::from(width), i64::from(height)],
                [0, i64::from(height)],
            )
            .unwrap(),
        )
        .unwrap();
        let opencl_device = expected_opencl.and_then(|offer| match offer.import_handle {
            OpenClImportHandle::GlOpaqueFd | OpenClImportHandle::GlOpaqueWin32 => {
                Some(OpenFxOpenClDevice::VulkanGl(OpenFxVulkanDevice {
                    device_uuid: offer.device_uuid,
                    driver_uuid: offer.driver_uuid,
                }))
            }
            OpenClImportHandle::Dx12Texture => {
                offer.dx12_adapter_luid.map(OpenFxOpenClDevice::Dx12)
            }
            _ => None,
        });
        let launch = || {
            let pending = OpenFxFilterSession::launch_selected_for_render(
                crate::openfx_host::OpenFxSessionRequest {
                    helper: &product,
                    inspection: &inspection,
                    plugin,
                    width,
                    height,
                    input_format: format,
                    project_geometry: EffectProjectGeometry::new(
                        width,
                        height,
                        mondrian_core::SampleAspectRatio::SQUARE,
                    )
                    .unwrap(),
                    context: OpenFxContext::Filter,
                    input_layout: OpenFxInputLayout::for_context(OpenFxContext::Filter).unwrap(),
                },
                crate::openfx_host::OpenFxExecutionProfile {
                    render_mode: OpenFxRenderMode::Independent,
                    transport: if device {
                        OpenFxFrameTransport::Viewport
                    } else {
                        OpenFxFrameTransport::CompleteImage
                    },
                    backend,
                    viewer_overlay: crate::openfx_host::OpenFxOverlayMode::Disabled,
                    callback_workers: 1,
                    parameter_bytes_support: crate::openfx_host::OpenFxBytesSupport::Disabled,
                    opencl_device,
                },
                None,
                &mut || Ok(()),
            )
            .unwrap();
            let OpenFxStartup::Ready(session) = pending.advance(None, &mut || Ok(())).unwrap()
            else {
                panic!("OpenFX qualification worker did not become ready");
            };
            session
        };
        let mut session = launch();
        let mut parameters = BTreeMap::from([
            (
                "NatronOfxParamProcessR".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(true)),
            ),
            (
                "NatronOfxParamProcessG".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(true)),
            ),
            (
                "NatronOfxParamProcessB".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(true)),
            ),
            (
                "NatronOfxParamProcessA".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
            ),
            (
                "premult".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Boolean(false)),
            ),
            (
                "mix".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
            ),
        ]);
        if device {
            parameters = BTreeMap::from([(
                "scale".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(0.5)),
            )]);
        }
        let timing = OpenFxRenderTiming {
            frame: 1.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 12.0,
        };
        let pid = session.worker_process_id();
        let mut owner = None;
        let right = width as i32;
        for request in [None, Some([3, 5, 66, 36]), Some([right, 0, right + 1, 1])] {
            let mut grant = Owner::default();
            let output = session
                .produce_image_with_owner(
                    &timing,
                    &parameters,
                    Some(EffectFloatImageInput::Complete(input.view())),
                    sampling,
                    None,
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    request,
                    &mut grant,
                )
                .unwrap();
            assert_eq!(
                output.domain().pixel_region(),
                [0, 0, width as i32, height as i32]
            );
            if let Some(expected) = expected_opencl {
                assert_eq!(
                    output.spec.opencl_buffer_interop,
                    request.is_none().then_some(expected),
                    "only a complete image can offer external buffer imports",
                );
            }
            let Admission::Memory(metadata) = grant.admissions[0] else {
                panic!("original metadata admission");
            };
            let mut source = 0;
            let mut output_grant = 0;
            for admission in &grant.admissions[1..] {
                match *admission {
                    Admission::Memory(total) => source = total - metadata - output_grant,
                    Admission::Output(pixels, total) => {
                        assert_eq!(pixels, output.layout().pixel_bytes());
                        output_grant = total - metadata - source;
                    }
                }
            }
            println!(
                "current Source bytes {source}; output bytes {}",
                output.layout().pixel_bytes()
            );
            let pixels = output.layout().pixel_bytes();
            let full_bytes = width as usize * height as usize * std::mem::size_of::<[f32; 4]>();
            let logical_source = if device && pixels > 0 {
                full_bytes
            } else {
                pixels
            };
            assert_eq!(source, expected_backing_extent(logical_source));
            if device && pixels > 0 {
                let memory_overhead = 8192 + std::mem::size_of::<Pending>();
                let device_buffers =
                    if backend == OpenFxRenderBackend::OpenClBuffers && pixels == full_bytes {
                        buffers - 1
                    } else {
                        buffers
                    };
                assert_eq!(
                    output_grant,
                    writable_attachment::retained_charge(pixels).unwrap()
                        + pixels
                        + device_buffers * full_bytes
                        + memory_overhead
                );
            }
            if let Some((pixels, origin)) = output.image() {
                for (row, samples) in
                    pixels.pixels().chunks_exact(pixels.width() as usize).enumerate()
                {
                    let start = (origin[1] as usize + row) * width as usize + origin[0] as usize;
                    for (sample, original) in
                        samples.iter().zip(&input.image().unwrap().0.pixels()[start..])
                    {
                        assert_eq!(
                            sample.map(f32::to_bits),
                            (if device {
                                [
                                    0.5 * original[0],
                                    0.5 * original[1],
                                    0.5 * original[2],
                                    original[3],
                                ]
                            } else {
                                [
                                    1.0 - original[0],
                                    1.0 - original[1],
                                    1.0 - original[2],
                                    original[3],
                                ]
                            })
                            .map(f32::to_bits)
                        );
                    }
                }
            }
            assert_eq!(session.worker_process_id(), pid);
            let observed = session.take_feedback().unwrap().snapshot.native_owner();
            assert_eq!(observed, *owner.get_or_insert(observed));
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if let Some(opencl_device) = opencl_device {
            let gpu = pollster::block_on(mondrian_renderer::GpuContext::new()).unwrap();
            let source = input.image().unwrap().0;
            let logical = std::mem::size_of_val(source.pixels());
            let (storage, physical) = match opencl_device {
                OpenFxOpenClDevice::VulkanGl(negotiated) => {
                    let release = gpu.vulkan_storage_release_owner().unwrap();
                    let allocator = release.allocator();
                    let capability = allocator.capability();
                    assert_eq!(capability.device_uuid, negotiated.device_uuid);
                    assert_eq!(capability.driver_uuid, Some(negotiated.driver_uuid));
                    let bytes = allocator.plan(logical as u64).unwrap().required_bytes();
                    (OpenClRendererOutput::Vulkan(release), bytes as usize)
                }
                #[cfg(target_os = "windows")]
                OpenFxOpenClDevice::Dx12(luid) => {
                    let allocator = gpu.dx12_output_allocator().unwrap();
                    assert_eq!(allocator.adapter_luid(), luid);
                    let plan = allocator.plan(source.width(), source.height()).unwrap();
                    (
                        OpenClRendererOutput::Dx12(allocator),
                        plan.allocation_bytes() as usize,
                    )
                }
                #[cfg(not(target_os = "windows"))]
                OpenFxOpenClDevice::Dx12(_) => unreachable!("DX12 was refused at Prepare"),
            };
            let make_offer = |max_retained_bytes| OpenClOutputOffer {
                storage: storage.clone(),
                max_retained_bytes,
                extent: source.extent(),
                source_format: mondrian_effects::EffectPlannedValueFormat::exact(format),
            };
            let assert_native = |output| match output {
                OpenFxImageDelivery::Vulkan(image) => {
                    assert!(matches!(&storage, OpenClRendererOutput::Vulkan(_)));
                    assert_eq!(image.layout.raster(), Some((source.extent(), [0, 0])));
                    assert_vulkan_gain(&gpu, image, source);
                }
                #[cfg(target_os = "windows")]
                OpenFxImageDelivery::Dx12 { layout, bytes, .. } => {
                    assert!(matches!(&storage, OpenClRendererOutput::Dx12(_)));
                    assert_eq!(layout.raster(), Some((source.extent(), [0, 0])));
                    assert_eq!(bytes, physical);
                }
                _ => panic!("expected renderer-owned native output"),
            };

            let mut denied = Owner {
                opencl_offer: Some(make_offer(physical)),
                deny_image_output: true,
                ..Owner::default()
            };
            let result = session.produce_image_delivery_with_owner(
                &timing,
                &parameters,
                Some(EffectFloatImageInput::Complete(input.view())),
                sampling,
                None,
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                None,
                None,
                &mut denied,
            );
            let (required_bytes, feedback) = match result {
                Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) => {
                    (required_bytes, feedback)
                }
                Err(error) => panic!("native output budget refusal lost its cause: {error}"),
                Ok(_) => panic!("denied native output was rendered"),
            };
            let mut output_charges = denied.admissions.iter().filter_map(|entry| match entry {
                Admission::Output(delivery, working) => Some((*delivery, *working)),
                _ => None,
            });
            assert_eq!(output_charges.next(), Some((physical, required_bytes)));
            assert_eq!(output_charges.next(), None);
            #[cfg(target_os = "windows")]
            if matches!(&storage, OpenClRendererOutput::Dx12(_)) {
                assert!(required_bytes >= 2 * physical);
            }
            assert_eq!(feedback.snapshot.native_owner(), owner.unwrap());
            assert!(session.process.pending_output.is_none());
            assert_eq!(session.worker_process_id(), pid);

            // Test refusal below physical capacity, Vulkan queue occupancy,
            // and recovery on the same instance with an admissible grant.
            for (limit, busy) in [(physical - 1, false), (physical, true), (physical, false)] {
                let occupancy = match (&storage, busy) {
                    (OpenClRendererOutput::Vulkan(queue), true) => {
                        Some(queue.try_reserve().unwrap().unwrap())
                    }
                    #[cfg(target_os = "windows")]
                    (OpenClRendererOutput::Dx12(_), true) => continue,
                    (_, false) => None,
                };
                let mut grant = Owner {
                    opencl_offer: Some(make_offer(limit)),
                    ..Owner::default()
                };
                let output = session
                    .produce_image_delivery_with_owner(
                        &timing,
                        &parameters,
                        Some(EffectFloatImageInput::Complete(input.view())),
                        sampling,
                        None,
                        None,
                        mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                        None,
                        None,
                        &mut grant,
                    )
                    .unwrap();
                let admitted_outputs: Vec<_> = grant
                    .admissions
                    .iter()
                    .filter_map(|entry| match entry {
                        Admission::Output(bytes, _) => Some(*bytes),
                        _ => None,
                    })
                    .collect();
                match output {
                    OpenFxImageDelivery::Raster(image) if busy || limit < physical => {
                        assert_eq!(admitted_outputs, [logical]);
                        let (image, origin) = image.into_image().unwrap();
                        assert_eq!(origin, [0, 0]);
                        assert_eq!(image.extent(), source.extent());
                        for (sample, &[r, g, b, a]) in image.pixels().iter().zip(source.pixels()) {
                            assert_eq!(
                                sample.map(f32::to_bits),
                                [0.5 * r, 0.5 * g, 0.5 * b, a].map(f32::to_bits)
                            );
                        }
                    }
                    native if !busy && limit == physical => {
                        assert_eq!(admitted_outputs, [physical]);
                        assert_native(native);
                    }
                    _ => panic!("output did not follow its output admission"),
                }
                drop(occupancy);
                assert_eq!(session.worker_process_id(), pid);
                assert_eq!(
                    session.take_feedback().unwrap().snapshot.native_owner(),
                    owner.unwrap()
                );
            }

            let mut canceling = launch();
            assert_ne!(canceling.worker_process_id(), pid);
            let canceled = std::cell::Cell::new(false);
            let mut canceling_owner = Owner {
                opencl_offer: Some(make_offer(physical)),
                canceled: Some(&canceled),
                ..Owner::default()
            };
            let gui = mondrian_effects::EffectProcessorGuiAdmission::CLOSED;
            let frame = EffectFloatImageInput::Complete(input.view());
            let mut surviving_image = None;
            let mut probe = ExternalOutputLoanProbe {
                on_publish: Some(|| {
                    // The original worker still owns the first loan when a
                    // second instance renders from the same GPU allocator.
                    let mut grant = Owner {
                        opencl_offer: Some(make_offer(physical)),
                        ..Owner::default()
                    };
                    let output = session
                        .produce_image_delivery_with_owner(
                            &timing,
                            &parameters,
                            Some(frame),
                            sampling,
                            None,
                            None,
                            gui,
                            None,
                            None,
                            &mut grant,
                        )
                        .unwrap();
                    surviving_image = Some(output);
                    canceled.set(true);
                }),
                cancellation_sent: false,
            };
            let result = canceling.invoke_frame_owned(
                &timing,
                &parameters,
                FrameRequest::processor_image(Some(frame), source.extent(), format, sampling, None),
                None,
                RenderObservation {
                    owner: &mut canceling_owner,
                    gui,
                    probe: &mut probe,
                },
                FrameAction::Image(ImageCoverage::Full, ImageTarget::Raster),
                reserve_native_output,
            );
            assert!(matches!(result, Err(OpenFxHostError::Canceled)));
            assert!(probe.on_publish.is_none());
            assert!(probe.cancellation_sent);
            assert_eq!(canceling.process.state, ProcessState::Settled);
            assert!(canceling.process.pending_output.is_none());
            assert!(canceling.take_feedback().is_none());
            assert_native(surviving_image.expect("second worker's native output"));
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(
                session.take_feedback().unwrap().snapshot.native_owner(),
                owner.unwrap()
            );
        }
        if device {
            // The same prepared definition can still be called through the
            // viewport entry. Its original memory reply owns the device buffers.
            let input = input.image().unwrap().0;
            let device_bytes = buffers * std::mem::size_of_val(input.pixels());
            let mut refused = Owner { deny_device_buffers: true, ..Owner::default() };
            let result = session.render_with_owner(
                &timing,
                &parameters,
                input,
                &[],
                None,
                mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                &mut refused,
            );
            let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, feedback }) = result
            else {
                panic!("large device refusal must remain recoverable: {result:?}");
            };
            let [Admission::Memory(metadata), Admission::Memory(total)] =
                refused.admissions.as_slice()
            else {
                panic!("expected metadata and a single refused device request");
            };
            assert_eq!(required_bytes, *metadata + device_bytes);
            assert_eq!(*total, required_bytes);
            assert_eq!(feedback.snapshot.native_owner(), owner.unwrap());
            let mut grant = Owner::default();
            let output = session
                .render_with_owner(
                    &timing,
                    &parameters,
                    input,
                    &[],
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    &mut grant,
                )
                .unwrap();
            let [Admission::Memory(metadata), Admission::Memory(total)] =
                grant.admissions.as_slice()
            else {
                panic!("expected the original Source metadata and transient memory replies");
            };
            assert_eq!(
                *total,
                *metadata + buffers * std::mem::size_of_val(input.pixels())
            );
            for (got, original) in output.pixels().iter().zip(input.pixels()) {
                assert_eq!(
                    *got,
                    [
                        0.5 * original[0],
                        0.5 * original[1],
                        0.5 * original[2],
                        original[3]
                    ]
                );
            }
            assert_eq!(
                session.take_feedback().unwrap().snapshot.native_owner(),
                owner.unwrap()
            );

            // The plugin names its current Source at unit gain. Denying
            // device buffers still permits that exact viewport publication.
            parameters.insert(
                "scale".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
            );
            let mut grant = Owner { deny_device_buffers: true, ..Owner::default() };
            let identity = session
                .render_with_owner(
                    &timing,
                    &parameters,
                    input,
                    &[],
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    &mut grant,
                )
                .unwrap();
            assert!(matches!(
                grant.admissions.as_slice(),
                [Admission::Memory(_)]
            ));
            assert_eq!(identity.extent(), input.extent());
            assert_eq!(identity.format(), input.format());
            assert!(identity
                .pixels()
                .iter()
                .zip(input.pixels())
                .all(|(got, source)| got.map(f32::to_bits) == source.map(f32::to_bits)));
            assert_eq!(session.worker_process_id(), pid);
            assert_eq!(
                session.take_feedback().unwrap().snapshot.native_owner(),
                owner.unwrap()
            );
        }
        session.shutdown().unwrap();
    }

    #[test]
    #[ignore = "requires normal Product and GeneratorProbe region_transport mode"]
    fn regional_output_preserves_rod_budget_and_owner() {
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_GENERATOR_MODE").unwrap(),
            "region_transport"
        );
        let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
        let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_BINARY").unwrap());
        let inspection = crate::openfx_adapter::inspect_openfx_binary(&product, &binary).unwrap();
        let plugin = inspection
            .plugins
            .iter()
            .find(|p| p.identifier == "org.mondrian.fixture.ofx-generator")
            .unwrap();
        let par = mondrian_core::SampleAspectRatio::new(2, 1).unwrap();
        let sampling =
            mondrian_core::ImageSampling::new(par, [mondrian_core::Rational::new(1, 1); 2])
                .unwrap();
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        );
        let mut session = OpenFxFilterSession::prepare_selected_for_render(
            crate::openfx_host::OpenFxSessionRequest {
                helper: &product,
                inspection: &inspection,
                plugin,
                width: 3,
                height: 2,
                input_format: format,
                project_geometry: EffectProjectGeometry::new(3, 2, par).unwrap(),
                context: OpenFxContext::Generator,
                input_layout: OpenFxInputLayout::for_context(OpenFxContext::Generator).unwrap(),
            },
            crate::openfx_host::OpenFxExecutionProfile::standard(
                OpenFxRenderMode::Independent,
                OpenFxFrameTransport::CompleteImage,
                OpenFxRenderBackend::Cpu,
                crate::openfx_host::OpenFxOverlayMode::Disabled,
            ),
            None,
            &mut || Ok(()),
        )
        .unwrap();
        let owner = session.processor_owner();
        let pid = session.worker_process_id();
        let terminal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let path =
                PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG").unwrap());
            let render_count = || {
                std::fs::read_to_string(&path)
                    .unwrap()
                    .lines()
                    .filter(|line| *line == "OfxImageEffectActionRender")
                    .count()
            };
            struct Grant {
                bytes: Vec<(usize, usize)>,
                allowed: bool,
                staging: Vec<usize>,
                staging_allowed: bool,
            }
            impl source_input::RenderOwner for Grant {
                fn observe(
                    &mut self,
                    _: OpenFxRenderObservation<'_>,
                ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError>
                {
                    Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                }
                fn acquire_memory(&mut self, total: usize) -> Result<bool, OpenFxHostError> {
                    self.staging.push(total);
                    Ok(self.staging_allowed)
                }
                fn acquire_image_output(
                    &mut self,
                    output: usize,
                    total: usize,
                ) -> Result<bool, OpenFxHostError> {
                    self.bytes.push((output, total));
                    Ok(self.allowed)
                }
            }
            let render = |session: &mut OpenFxFilterSession, frame, region, grant: &mut Grant| {
                session.produce_image_with_owner(
                    &OpenFxRenderTiming {
                        frame,
                        frame_rate: 24.0,
                        first_frame: 0.0,
                        last_frame: 12.0,
                    },
                    &BTreeMap::new(),
                    None,
                    sampling,
                    None,
                    None,
                    mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                    region,
                    grant,
                )
            };
            let mut grant = Grant {
                bytes: vec![],
                allowed: false,
                staging: vec![],
                staging_allowed: false,
            };
            let before = render_count();
            let absent = render(&mut session, 1.0, Some([10, 0, 12, 1]), &mut grant).unwrap();
            assert_eq!(absent.domain().pixel_region(), [-1, -1, 4, 3]);
            assert!(absent.image().is_none() && grant.bytes.is_empty());
            let region = Some([1, -2, 4, 1]);
            let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes, .. }) =
                render(&mut session, 1.0, region, &mut grant)
            else {
                panic!("regional target requires one retryable grant");
            };
            assert_eq!(render_count(), before);
            let payload = 3 * 2 * 16;
            let scratch = 5 * 4 * 16;
            assert_eq!(grant.bytes, [(payload, required_bytes)]);
            assert!(required_bytes >= 2 * payload);
            assert!(grant.staging.is_empty());
            grant.allowed = true;
            let Err(OpenFxHostError::PreflightBudgetRefused { required_bytes: refused, .. }) =
                render(&mut session, 1.0, region, &mut grant)
            else {
                panic!("private staging requires admission before Render");
            };
            let staged_peak = required_bytes + scratch;
            assert_eq!(refused, staged_peak);
            assert_eq!(grant.staging, [staged_peak]);
            assert_eq!(render_count(), before);
            grant.staging_allowed = true;
            let value = render(&mut session, 1.0, region, &mut grant).unwrap();
            assert_eq!(grant.bytes, [(payload, required_bytes); 3]);
            assert_eq!(grant.staging, [staged_peak; 2]);
            assert_eq!(value.pixel_bounds(), [1, -1, 4, 1]);
            assert_eq!(value.domain().pixel_region(), [-1, -1, 4, 3]);
            let (image, origin) = value.image().unwrap();
            assert_eq!(origin, [1, 1]);
            assert_eq!(
                image.extent(),
                mondrian_effects::EffectFrameExtent::new(3, 2)
            );
            for (pixel, (y, x)) in image
                .pixels()
                .iter()
                .zip([0, -1].into_iter().flat_map(|y| (1..4).map(move |x| (y, x))))
            {
                assert_eq!(
                    *pixel,
                    [(x + 4) as f32 / 16.0, (y + 3) as f32 / 8.0, 1.0 / 16.0, 1.0]
                );
            }
            assert_eq!(render_count(), before + 1);
            let full = render(&mut session, 3.0, None, &mut grant).unwrap();
            assert_eq!(full.pixel_bounds(), [0, 0, 3, 2]);
            assert_eq!(full.layout().pixel_bytes(), payload);
            assert_eq!(session.processor_owner(), owner);
            assert_eq!(session.worker_process_id(), pid);
        }));
        let shutdown = session.shutdown();
        if let Err(panic) = terminal {
            std::panic::resume_unwind(panic);
        }
        shutdown.unwrap();
    }

    fn spec() -> ImageSpec {
        ImageSpec::from_native(
            NativeImageSpec {
                domain: NativeOutputDomain {
                    canonical_rod: [-2., -2., 3., 4.],
                    pixel_rod: [-2, -2, 3, 4],
                },
                bounds: [-2, -2, 3, 4],
                bytes: 5 * 6 * 16,
                row_bytes: 5 * 16,
                components: OpenFxClipComponent::Rgba as c_int,
                depth: NativePixelDepth::Float as c_int,
                alpha: 1,
                device_source_depth: 0,
                backend_bytes: 0,
                metal_device_registry_id: 0,
                opencl_buffer_interop: NativeOpenClBufferInterop::default(),
            },
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .unwrap()
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn external_buffer_offer_requires_the_complete_opencl_output() {
        let image = spec();
        let raw = NativeOpenClBufferInterop {
            device_uuid: [1; 16],
            driver_uuid: [2; 16],
            import_handle: if cfg!(target_os = "linux") { 1 } else { 2 },
            dx12_adapter_luid: 0,
        };
        let candidate = OpenClBufferInterop::from_native(raw).unwrap().unwrap();
        candidate.validate().unwrap();
        assert!(OpenClBufferInterop::from_native(NativeOpenClBufferInterop {
            import_handle: 0,
            ..raw
        })
        .is_err());
        assert!(OpenClBufferInterop { driver_uuid: [0; 16], ..candidate }.validate().is_err());

        let full = ImageSpec {
            device_source_depth: Some(NativePixelDepth::Float),
            backend_bytes: 2 * image.bytes,
            opencl_buffer_interop: Some(candidate),
            ..image
        };
        full.validate().unwrap();
        full.validate_backend(OpenFxRenderBackend::OpenClBuffers).unwrap();
        // Metal can report exactly the same staging byte count for this frame.
        assert!(full.validate_backend(OpenFxRenderBackend::MetalBuffers).is_err());
        let json = serde_json::to_string(&full).unwrap();
        assert_eq!(serde_json::from_str::<ImageSpec>(&json).unwrap(), full);

        let [left, bottom, right, top] = full.bounds;
        let cropped = ImageSpec {
            bounds: [left, bottom, right, top - 1],
            bytes: full.bytes - full.row_bytes,
            ..full
        };
        assert!(cropped.validate().is_err());
        assert!(ImageSpec { metal_device_registry_id: 1, ..full }.validate().is_err());
        assert!(ImageSpec {
            bounds: [0; 4],
            bytes: 0,
            row_bytes: 0,
            backend_bytes: 0,
            device_source_depth: None,
            ..full
        }
        .validate()
        .is_err());
    }

    #[test]
    fn pending_output_charges_shared_backing_until_commit_or_discard() {
        use super::super::image_scratch::OpenFxImageScratch;
        use mondrian_effects::{EffectColorDomain, EffectValueFormat, EffectWorkingPrecision};

        let image = spec();
        let charge = image.backing_charge().unwrap();
        let scratch = OpenFxImageScratch::default().start_action(charge);
        let reserve = || {
            PendingRaster::acquire(image, None, Some((scratch.clone(), charge)), &mut || Ok(()))
                .unwrap()
        };
        let pending = reserve();
        assert_eq!(scratch.retained_output_bytes(), charge);
        assert!(
            !scratch.can_allocate(1),
            "Source cannot spend the same idle grant"
        );
        assert!(scratch.borrow_output(image.raster_byte_len()).is_none());
        assert_eq!(scratch.release_idle(), 0);
        drop(pending);
        assert_eq!(scratch.retained_bytes(), 0);
        assert!(scratch.can_allocate(1));

        let pending = reserve();
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            image.alpha(),
        );
        pending.finish(image, 8, format, &mut || Ok(()), &mut ()).unwrap();
        assert_eq!(scratch.retained_output_bytes(), charge);
        let scratch = scratch.start_action(charge);
        assert!(scratch.borrow_output(image.raster_byte_len()).is_some());
        assert_eq!(scratch.release_idle_active(), charge);
    }

    use crate::openfx_host::shared_frame_tests::expected_viewport_extent as expected_backing_extent;

    #[cfg(target_os = "macos")]
    #[test]
    fn output_fileport_checks_extent_and_requires_write_access() {
        let (mut sender, receiver) = source_transfer::test_pair();
        let image = spec();
        let pending = PendingRaster::acquire(image, None, None, &mut || Ok(())).unwrap();
        let wrong_size = expected_backing_extent(image.bytes) + 1;
        assert!(pending.reply(&mut sender).unwrap().claim(wrong_size, Some(&receiver)).is_err());

        let (_writer, reader) = anonymous_frame::create_read_delivery(image.bytes).unwrap();
        let ticket = sender.reserve().unwrap();
        sender.send(&reader, ticket).unwrap();
        let readonly = TargetReply::Fileport { ticket };
        assert!(readonly.claim(image.bytes, Some(&receiver)).is_err());

        let reply = pending.reply(&mut sender).unwrap();
        let file = reply.claim(image.bytes, Some(&receiver)).unwrap().unwrap();
        assert_eq!(
            file.metadata().unwrap().len(),
            expected_backing_extent(image.bytes) as u64
        );
    }

    #[test]
    fn packed_publication_accounts_for_native_planes_and_one_graph_frame() {
        let full = spec();
        let overhead = 8192 + std::mem::size_of::<Pending>();
        let width = full.extent().unwrap().width() as usize;
        let height = full.extent().unwrap().height() as usize;
        let rgba_bytes =
            width * height * NativePixelDepth::Float.pixel_bytes(OpenFxClipComponent::Rgba);
        for (components, alpha) in [
            (OpenFxClipComponent::Rgb, 2),
            (OpenFxClipComponent::Alpha, 0),
        ] {
            let pixel_bytes = NativePixelDepth::Float.pixel_bytes(components);
            let domain = NativeOutputDomain {
                canonical_rod: full.domain.canonical_region(),
                pixel_rod: full.domain.pixel_region(),
            };
            let native_components = components as c_int;
            let input = NativeImageSpec {
                domain,
                bounds: full.bounds,
                bytes: width * height * pixel_bytes,
                row_bytes: width * pixel_bytes,
                components: native_components,
                depth: NativePixelDepth::Float as c_int,
                alpha,
                device_source_depth: 0,
                backend_bytes: 0,
                metal_device_registry_id: 0,
                opencl_buffer_interop: NativeOpenClBufferInterop::default(),
            };
            let native =
                ImageSpec::from_native(input, mondrian_core::ImageSampling::UNIT_SQUARE).unwrap();
            assert_eq!(
                native.required_bytes().unwrap(),
                rgba_bytes + writable_attachment::retained_charge(input.bytes).unwrap() + overhead
            );
            let region = ImageSpec::from_native(
                NativeImageSpec {
                    bounds: [
                        full.bounds[0],
                        full.bounds[1],
                        full.bounds[0] + 1,
                        full.bounds[1] + 1,
                    ],
                    row_bytes: pixel_bytes,
                    bytes: pixel_bytes,
                    ..input
                },
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .unwrap();
            assert_eq!(
                region.required_bytes().unwrap(),
                writable_attachment::retained_charge(pixel_bytes).unwrap()
                    + NativePixelDepth::Float.pixel_bytes(OpenFxClipComponent::Rgba)
                    + overhead
            );
            assert!(region.needs_cpu_staging());
            assert!(ImageSpec::from_native(
                NativeImageSpec { row_bytes: input.row_bytes + 4, ..input },
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .is_err());
        }
    }

    #[test]
    fn complete_image_packet_rejects_wrong_support_stride_storage_and_unknown_fields() {
        let original = spec();
        for candidate in [
            ImageSpec { bounds: [0, 0, 5, 6], ..original },
            ImageSpec { row_bytes: 5 * 16 - 1, ..original },
            ImageSpec { bytes: 5 * 6 * 16 - 16, ..original },
        ] {
            assert!(candidate.validate().is_err());
        }
        let mut packet = serde_json::to_value(original).unwrap();
        let mut stale = packet.clone();
        stale.as_object_mut().unwrap().remove("components");
        assert!(serde_json::from_value::<ImageSpec>(stale).is_err());
        let mut missing_depth = packet.clone();
        missing_depth.as_object_mut().unwrap().remove("depth");
        assert!(serde_json::from_value::<ImageSpec>(missing_depth).is_err());
        packet["unowned_pointer"] = serde_json::json!(42);
        assert!(serde_json::from_value::<ImageSpec>(packet).is_err());
        let packet = serde_json::json!({"kind":"render", "purpose":{"image":"full"}});
        assert!(
            serde_json::from_value::<Request>(packet).is_err(),
            "purpose alone never grants invocation ownership"
        );
    }

    #[test]
    fn output_coverage_binds_exact_region_and_excludes_separate_native_staging() {
        let full = spec();
        let region = ImageCoverage::PixelBounds([-3, 0, 1, 2]);
        let selected = ImageSpec {
            bounds: [-2, 0, 1, 2],
            bytes: 3 * 2 * 16,
            row_bytes: 3 * 16,
            ..full
        };
        region.validate_spec(selected).unwrap();
        assert!(region.validate_spec(full).is_err());
        assert!(ImageCoverage::Full.validate_spec(selected).is_err());
        assert!(ImageCoverage::PixelBounds([1, 0, 0, 2]).validate().is_err());
        assert_eq!(
            selected.required_bytes().unwrap(),
            full.required_bytes().unwrap() - expected_backing_extent(full.bytes) - full.bytes
                + expected_backing_extent(selected.bytes)
                + selected.bytes,
        );
        assert!(selected.needs_cpu_staging());
        let device_bytes = 2 * full.bytes;
        let with_device = ImageSpec {
            device_source_depth: Some(NativePixelDepth::Float),
            backend_bytes: device_bytes,
            ..selected
        };
        assert_eq!(
            with_device.required_bytes().unwrap(),
            selected.required_bytes().unwrap() + device_bytes,
        );
        assert!(!with_device.needs_cpu_staging());
        for source_depth in [NativePixelDepth::Half, NativePixelDepth::Float] {
            for output_depth in [NativePixelDepth::Half, NativePixelDepth::Float] {
                let source_bytes = full.bytes / (4 / source_depth.sample_bytes());
                let output_bytes = full.bytes / (4 / output_depth.sample_bytes());
                let staging = source_bytes.max(output_bytes);
                for (backend, backend_bytes) in [
                    (OpenFxRenderBackend::MetalBuffers, staging + output_bytes),
                    (
                        OpenFxRenderBackend::OpenClBuffers,
                        staging + source_bytes + output_bytes,
                    ),
                ] {
                    let spec = ImageSpec {
                        bytes: selected.bytes / (4 / output_depth.sample_bytes()),
                        row_bytes: selected.row_bytes / (4 / output_depth.sample_bytes()),
                        depth: output_depth,
                        device_source_depth: Some(source_depth),
                        backend_bytes,
                        ..selected
                    };
                    assert!(region.validate_spec(spec).is_ok());
                    assert!(spec.validate_backend(backend).is_ok());
                    assert!(spec.validate_backend(OpenFxRenderBackend::Cpu).is_err());
                    if backend == OpenFxRenderBackend::OpenClBuffers {
                        let full_spec = ImageSpec {
                            bounds: full.bounds,
                            bytes: output_bytes,
                            row_bytes: full.row_bytes / (4 / output_depth.sample_bytes()),
                            ..spec
                        };
                        let borrowed = ImageSpec {
                            backend_bytes: source_bytes + output_bytes,
                            ..full_spec
                        };
                        assert!(borrowed.validate_backend(backend).is_ok());
                        assert!(full_spec.validate_backend(backend).is_err());
                        assert!(ImageSpec { backend_bytes: borrowed.backend_bytes, ..spec }
                            .validate_backend(backend)
                            .is_err());
                    }
                    assert!(ImageSpec { backend_bytes: backend_bytes + 1, ..spec }
                        .validate()
                        .is_err());
                }
            }
        }
        assert!(ImageSpec { backend_bytes: 2 * selected.bytes, ..selected }.validate().is_err());
        let empty = ImageSpec { bounds: [0; 4], row_bytes: 0, bytes: 0, ..full };
        assert!(ImageCoverage::Full.validate_spec(empty).is_err());
        assert!(region.validate_spec(empty).is_err());
        ImageCoverage::PixelBounds([5, 0, 6, 1]).validate_spec(empty).unwrap();
    }

    #[test]
    fn opencl_float_to_half_borrows_only_if_output_holds_a_source_row() {
        let width = 5;
        for height in [1, 2] {
            let source_row_bytes = width as usize * size_of::<[f32; 4]>();
            let source_bytes = height as usize * source_row_bytes;
            let output_bytes = source_bytes / 2;
            let bounds = [0, 0, width, height];
            let native = NativeImageSpec {
                domain: NativeOutputDomain {
                    canonical_rod: bounds.map(f64::from),
                    pixel_rod: bounds,
                },
                bounds,
                bytes: output_bytes,
                row_bytes: source_row_bytes / 2,
                components: OpenFxClipComponent::Rgba as c_int,
                depth: NativePixelDepth::Half as c_int,
                alpha: 1,
                device_source_depth: NativePixelDepth::Float as c_int,
                backend_bytes: source_bytes
                    + output_bytes
                    + if height == 1 { source_bytes } else { 0 },
                metal_device_registry_id: 0,
                opencl_buffer_interop: NativeOpenClBufferInterop::default(),
            };
            let spec =
                ImageSpec::from_native(native, mondrian_core::ImageSampling::UNIT_SQUARE).unwrap();
            spec.validate_backend(OpenFxRenderBackend::OpenClBuffers).unwrap();
        }
    }

    #[test]
    fn complete_image_origin_uses_original_producer_plane_with_checked_range() {
        let image = spec();
        assert_eq!(image.origin(3).unwrap(), [-2, -1]);
        assert_ne!(image.origin(3).unwrap(), image.origin(6).unwrap());
        assert!(image.origin(u32::MAX).is_err());
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        );
        let layout = OpenFxImageLayout::from_domain(image.domain, 3, format).unwrap();
        assert_eq!(layout.domain(), image.domain);
        assert_eq!(layout.pixel_bounds(), image.bounds);
        assert_eq!(layout.row_bytes(), image.row_bytes);
        assert_eq!(layout.pixel_bytes(), image.bytes);
        assert_eq!(
            layout.raster(),
            Some((mondrian_effects::EffectFrameExtent::new(5, 6), [-2, -1]))
        );
        assert_eq!(layout.format().alpha(), image.alpha());
        assert!(OpenFxImageLayout::from_domain(image.domain, u32::MAX, format).is_err());
        assert!(
            image.required_bytes().unwrap() >= 2 * image.bytes + std::mem::size_of::<Pending>()
        );
    }

    #[test]
    fn parent_target_retains_top_down_hdr_rows_after_backing_is_retired() {
        let spec = spec();
        let mut pending = PendingRaster::acquire(spec, None, None, &mut || Ok(())).unwrap();
        #[cfg(not(target_os = "macos"))]
        let backing = pending.reply().unwrap();
        let expected: Vec<[f32; 4]> =
            (0..30).map(|i| [i as f32 / 4., -(i as f32), 7., 1.5]).collect();
        std::sync::Arc::get_mut(&mut pending.backing)
            .unwrap()
            .contents_mut()
            .copy_from_slice(bytemuck::cast_slice(&expected));
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        );
        let image = pending.finish(spec, 3, format, &mut || Ok(()), &mut ()).unwrap();
        #[cfg(not(target_os = "macos"))]
        assert!(
            backing.claim(spec.bytes).is_err(),
            "terminal read retires the temporary backing"
        );
        assert_eq!(image.image().unwrap().0.pixels(), expected);
        assert_eq!(image.image().unwrap().1, [-2, -1]);
    }

    #[test]
    fn integer_targets_publish_normalized_float_pixels_from_top_down_rows() {
        use mondrian_effects::{EffectColorDomain, EffectValueFormat, EffectWorkingPrecision};

        let full = spec();
        for depth in [NativePixelDepth::Byte, NativePixelDepth::Short] {
            let max = match depth {
                NativePixelDepth::Byte => u8::MAX as u16,
                NativePixelDepth::Short => u16::MAX,
                NativePixelDepth::Float | NativePixelDepth::Half => unreachable!(),
            };
            for (components, alpha) in [
                (OpenFxClipComponent::Rgba, ColorFrameAlpha::StraightFloat),
                (OpenFxClipComponent::Rgb, ColorFrameAlpha::Opaque),
                (OpenFxClipComponent::Alpha, ColorFrameAlpha::StraightFloat),
            ] {
                let stride = depth.pixel_bytes(components);
                let width = full.extent().unwrap().width() as usize;
                let count = full.bytes / NativePixelDepth::Float.pixel_bytes(full.components);
                let spec = ImageSpec {
                    depth,
                    components,
                    domain: OpenFxOutputDomain::from_native(
                        NativeOutputDomain {
                            canonical_rod: full.domain.canonical_region(),
                            pixel_rod: full.domain.pixel_region(),
                        },
                        alpha,
                        full.domain.sampling(),
                    )
                    .unwrap(),
                    bytes: stride * count,
                    row_bytes: stride * width,
                    ..full
                };
                assert_eq!(
                    spec.required_bytes().unwrap(),
                    writable_attachment::retained_charge(spec.bytes).unwrap()
                        + full.bytes
                        + 8192
                        + size_of::<Pending>()
                );
                assert!(ImageSpec { row_bytes: spec.row_bytes + stride, ..spec }
                    .validate()
                    .is_err());
                assert!(ImageSpec { backend_bytes: 2 * full.bytes, ..spec }.validate().is_err());
                let mut pending = PendingRaster::acquire(spec, None, None, &mut || Ok(())).unwrap();
                let mut expected = Vec::with_capacity(count);
                for (index, pixel) in std::sync::Arc::get_mut(&mut pending.backing)
                    .unwrap()
                    .contents_mut()
                    .chunks_exact_mut(stride)
                    .enumerate()
                {
                    let row_sample = (index % usize::from(max)) as u16;
                    let lanes = [row_sample, max - row_sample, max / 2, max / 3];
                    let input: &[u16] = match components {
                        OpenFxClipComponent::Rgba => &lanes,
                        OpenFxClipComponent::Rgb => &lanes[..3],
                        OpenFxClipComponent::Alpha => &lanes[..1],
                    };
                    for (slot, &value) in pixel.chunks_exact_mut(depth.sample_bytes()).zip(input) {
                        match depth {
                            NativePixelDepth::Byte => slot[0] = value as u8,
                            NativePixelDepth::Short => slot.copy_from_slice(&value.to_ne_bytes()),
                            NativePixelDepth::Float | NativePixelDepth::Half => unreachable!(),
                        }
                    }
                    let normalized = lanes.map(|sample| f32::from(sample) / f32::from(max));
                    expected.push(match components {
                        OpenFxClipComponent::Rgba => normalized,
                        OpenFxClipComponent::Rgb => {
                            [normalized[0], normalized[1], normalized[2], 1.0]
                        }
                        OpenFxClipComponent::Alpha => [0.0, 0.0, 0.0, normalized[0]],
                    });
                }
                let format = EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    alpha,
                );
                let image = pending.finish(spec, 3, format, &mut || Ok(()), &mut ()).unwrap();
                let (pixels, origin) = image.image().unwrap();
                assert_eq!(pixels.pixels(), expected);
                assert_eq!(origin, full.origin(3).unwrap());
                assert_eq!(spec.graph_pixel_bytes(), full.bytes);
                assert_eq!(image.layout().pixel_bytes(), full.bytes);
            }
        }
    }

    #[test]
    fn owner_stop_precedes_allocation_and_prevents_pixel_publication() {
        assert!(matches!(
            PendingRaster::acquire(spec(), None, None, &mut || Err(OpenFxHostError::Canceled)),
            Err(OpenFxHostError::Canceled)
        ));
        let pending = PendingRaster::acquire(spec(), None, None, &mut || Ok(())).unwrap();
        #[cfg(not(target_os = "macos"))]
        let backing = pending.reply().unwrap();
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::PremultipliedFloat,
        );
        assert!(matches!(
            pending.finish(
                spec(),
                3,
                format,
                &mut || Err(OpenFxHostError::Canceled),
                &mut ()
            ),
            Err(OpenFxHostError::Canceled)
        ));
        #[cfg(not(target_os = "macos"))]
        assert!(backing.claim(spec().bytes).is_err());
    }
}
